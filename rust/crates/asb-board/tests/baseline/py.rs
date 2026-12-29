//! The Python rules against `fixtures/board-py.json`, which `fixtures/make-board-py.py` made with Python.

use std::collections::HashMap;
use std::ffi::CString;
use std::sync::LazyLock;

use asb_board::logic::py;
use asb_core::folder;
use asb_core::js::{self, LocalFields};
use serde_json::{Value, json};

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-py.json");
    let file = std::env::var("ASB_BOARD_PY").unwrap_or_else(|_| default.into());
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
});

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

fn float(value: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(str(value), 16).unwrap())
}

fn bytes(value: &Value) -> Vec<u8> {
    let hex = str(value);
    (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect()
}

#[test]
fn number_formats() {
    each("numbers", |row| {
        let value = float(&row[0]);
        let mut results =
            vec![(py::format_general(value).into(), row[1].clone()), (py::float_text(value).into(), row[2].clone())];
        if value.is_finite() {
            results.extend([
                (format!("{value:.0}").into(), row[3].clone()),
                (format!("{value:.1}").into(), row[4].clone()),
                (format!("{value:.2}").into(), row[5].clone()),
                (py::group_thousands(&format!("{value:.2}")).into(), row[6].clone()),
            ]);
        }
        results
    });
    each("groups", |row| vec![(py::group_thousands(str(&row[0])).into(), row[1].clone())]);
}

#[test]
fn rounding() {
    each("rounds", |row| {
        let value = float(&row[0]);
        let mut results = Vec::new();
        if !row[1].is_null() {
            results.push((py::round_half_even(value).to_string().into(), row[1].clone()));
        }
        if !row[2].is_null() {
            results.push((format!("{:016x}", py::round_digits(value, 3).to_bits()).into(), row[2].clone()));
        }
        results
    });
}

#[test]
fn floor_division_and_remainder() {
    each("divisions", |row| {
        let (a, b) = (float(&row[0]), float(&row[1]));
        let bits = |value: f64| Value::from(format!("{:016x}", value.to_bits()));
        vec![(bits(py::floor_div(a, b)), row[2].clone()), (bits(py::floor_rem(a, b)), row[3].clone())]
    });
    each("integers", |row| {
        let (a, b) = (row[0].as_i64().unwrap(), row[1].as_i64().unwrap());
        vec![(a.div_euclid(b).into(), row[2].clone()), (a.rem_euclid(b).into(), row[3].clone())]
    });
}

#[test]
fn text_length_space_and_case() {
    each("texts", |row| {
        let text = str(&row[0]);
        vec![
            (py::char_len(text).into(), row[1].clone()),
            (py::strip(text).into(), row[2].clone()),
            (text.trim_start_matches(py::is_space).into(), row[3].clone()),
            (text.trim_end_matches(py::is_space).into(), row[4].clone()),
            (py::split(text).collect::<Vec<_>>().into(), row[5].clone()),
            (py::split_whitespace_join(text).into(), row[6].clone()),
            (py::casefold(text).into(), row[7].clone()),
            (py::lower(text).into(), row[8].clone()),
            (py::repr_text(text).into(), row[9].clone()),
            (py::json_dumps(&text.into()).into(), row[10].clone()),
        ]
    });
    each("cuts", |row| vec![(py::first_chars(str(&row[0]), row[1].as_u64().unwrap() as usize).into(), row[2].clone())]);
    each("capitals", |row| vec![(py::capitalize(str(&row[0])).into(), row[1].clone())]);
}

/// Each character, also one that Rust knows and Python does not.
#[test]
fn character_classes_and_case_of_every_character() {
    let table = &VALUES["characters"];
    let set = |name: &str| {
        let mut set = vec![false; 0x11_0000];
        for run in table[name].as_array().unwrap() {
            set[run[0].as_u64().unwrap() as usize..=run[1].as_u64().unwrap() as usize].fill(true);
        }
        set
    };
    let changes = |name: &str| -> HashMap<u64, &str> {
        table[name].as_array().unwrap().iter().map(|row| (row[0].as_u64().unwrap(), str(&row[1]))).collect()
    };
    let (space, printable) = (set("space"), set("printable"));
    let (after_sigma, before_sigma) = (set("afterSigma"), set("beforeSigma"));
    let (folds, capitals, lowers) = (changes("casefold"), changes("capitalize"), changes("lower"));
    let mut failures = Vec::new();
    for char in '\0'..=char::MAX {
        let code = char as usize;
        let text = char.to_string();
        let changed = |changes: &HashMap<u64, &str>| changes.get(&(code as u64)).copied().unwrap_or(&text).to_owned();
        if py::is_space(char) != space[code]
            || py::is_printable(char) != printable[code]
            || py::casefold(&text) != changed(&folds)
            || py::capitalize(&text) != changed(&capitals)
            || py::lower(&text) != changed(&lowers)
            // A sigma after a letter has its own form, which the table `texts` covers.
            || char != 'Σ' && py::capitalize(&format!("x{char}")) != format!("X{}", changed(&lowers))
            || py::lower(&format!("aΣ{char}b")).starts_with("aσ") != after_sigma[code]
            || py::lower(&format!("{char}Σ")).ends_with('ς') != before_sigma[code]
        {
            failures.push(format!("{code:x}"));
        }
    }
    assert!(failures.is_empty(), "{} characters differ: {}", failures.len(), failures.join(" "));
}

#[test]
fn sorted_is_by_code_point_and_stable() {
    each("orders", |row| {
        let items: Vec<&str> = row[0].as_array().unwrap().iter().map(str).collect();
        let sorted = |order: &dyn Fn(&&str, &&str) -> std::cmp::Ordering| {
            let mut items = items.clone();
            items.sort_by(order);
            Value::from(items)
        };
        vec![
            (sorted(&|a, b| a.cmp(b)), row[1].clone()),
            (sorted(&|a, b| py::char_len(a).cmp(&py::char_len(b))), row[2].clone()),
            (sorted(&|a, b| py::char_len(b).cmp(&py::char_len(a))), row[3].clone()),
        ]
    });
}

/// The texts of a value as in the table: `json.dumps`, the compact form, `str`, and `bool`.
fn forms(value: &Value) -> Value {
    json!([py::json_dumps(value), py::json_dumps_compact(value), py::str_of(value), py::truthy(value)])
}

/// The texts of a lossless value as in the table: `json.dumps` and the compact form.
fn lossless_forms(value: &Value) -> Value {
    json!([py::json_dumps_lossless(value), py::json_dumps_compact_lossless(value)])
}

#[test]
fn json_loads_dumps_errors_and_truth() {
    each("json", |row| {
        let (result, lossless) = (py::json_loads(str(&row[0])), py::json_loads_lossless(str(&row[0])));
        vec![
            (result.as_ref().err().cloned().into(), row[1].clone()),
            (result.as_ref().ok().map(forms).into(), row[2].clone()),
            (lossless.as_ref().err().cloned().into(), row[1].clone()),
            (lossless.as_ref().ok().map(lossless_forms).into(), row[3].clone()),
        ]
    });
    each("jsonBytes", |row| {
        let bytes = bytes(&row[0]);
        let (result, lossless) = (py::json_loads_bytes(&bytes), py::json_loads_bytes_lossless(&bytes));
        vec![
            (result.as_ref().err().cloned().into(), row[1].clone()),
            (result.as_ref().ok().map(forms).into(), row[2].clone()),
            (lossless.as_ref().err().cloned().into(), row[1].clone()),
            (lossless.as_ref().ok().map(lossless_forms).into(), row[3].clone()),
        ]
    });
}

/// A value below 1,000 others is `null`, and the text around it stays (D-03). The error is the one of Python at each depth.
#[test]
fn json_loads_of_a_deep_value() {
    each("jsonDeep", |row| {
        let parts = row[0].as_array().unwrap();
        let text: String = parts.iter().map(|part| str(&part[0]).repeat(part[1].as_u64().unwrap() as usize)).collect();
        let result = py::json_loads(&text);
        if let Ok(value) = &result {
            assert_eq!(value["error"], "text");
        }
        vec![(result.err().into(), row[1].clone())]
    });
    let nested = |count: usize| "[".repeat(count) + &"]".repeat(count);
    assert_eq!(py::json_dumps(&py::json_loads(&nested(1000)).unwrap()), nested(1000));
    let cut = "[".repeat(1000) + "null" + &"]".repeat(1000);
    assert_eq!(py::json_dumps(&py::json_loads(&nested(1001)).unwrap()), cut);
    assert_eq!(py::json_dumps(&py::json_loads(&nested(9998)).unwrap()), cut);
    assert_eq!(py::json_dumps_lossless(&py::json_loads_lossless(&nested(1000)).unwrap()), nested(1000));
    // The form that writes again refuses it, so nothing is lost.
    assert!(py::json_loads_lossless(&nested(1001)).is_err());
}

#[test]
fn json_loads_keeps_the_type_of_a_number() {
    let numbers = "[1, 1.0, true, 9223372036854775808, 18446744073709551616, -9223372036854775809, 1e20, NaN, Infinity, \"1\", {}]";
    let value = py::json_loads(numbers).unwrap();
    let numbers = value.as_array().unwrap();
    let ints: Vec<_> = numbers.iter().map(py::is_int).collect();
    assert_eq!(ints, [true, false, false, true, true, true, false, false, false, false, false]);
    let floats: Vec<_> = numbers.iter().map(|value| py::float_of(value).map(py::float_text)).collect();
    let expected =
        ["1.0", "1.0", "-", "9.223372036854776e+18", "1.8446744073709552e+19", "-9.223372036854776e+18", "1e+20"];
    let expected =
        expected.into_iter().chain(["nan", "inf", "-", "-"]).map(|text| (text != "-").then(|| text.to_owned()));
    assert_eq!(floats, expected.collect::<Vec<_>>());
}

/// Also the key of the numbers that `serde_json` does not have, when the source has it.
#[test]
fn json_dumps_of_a_text_with_the_marker_character() {
    let source = r#"{"\ufdd0number": "1"}"#;
    assert_eq!(py::json_dumps_lossless(&py::json_loads_lossless(source).unwrap()), source);
    let value = py::json_loads(source).unwrap();
    assert_eq!((py::float_of(&value), py::is_int(&value), py::truthy(&value)), (None, false, true));
    let object = r#"{"\ufdd0number": ""}"#;
    assert!(py::truthy(&py::json_loads(object).unwrap()));
    // A text that ASB made itself has no marker.
    let value = json!(["\u{fdd0}", "\u{fdd0}d83", "\u{fdd0}zzzz", "\u{fdd0}é", "\u{fdd0}0041"]);
    let expected = r#"["\ufdd0","\ufdd0d83","\ufdd0zzzz","\ufdd0\u00e9","\ufdd00041"]"#;
    assert_eq!([py::json_dumps_compact(&value), py::json_dumps_compact_lossless(&value)], [expected, expected]);
    assert_eq!(py::json_dumps(&"\u{fdd0}d83d".into()), r#""\ufdd0d83d""#);
}

#[test]
fn read_text_newlines_and_decode_errors() {
    each("readText", |row| {
        let result = py::read_text(&bytes(&row[0]));
        vec![(result.clone().ok().into(), row[1].clone()), (result.err().into(), row[2].clone())]
    });
}

/// One test for all locales, because the locale belongs to the process. A locale that this system does not have is left out.
#[test]
fn strftime_in_each_locale() {
    let set_locale = |name: &Value| {
        let name = CString::new(str(name)).unwrap();
        // The name ends with 0, and no other test of this program uses the locale.
        #[allow(unsafe_code)]
        let found = unsafe { !libc::setlocale(libc::LC_ALL, name.as_ptr()).is_null() };
        if !found {
            eprintln!("no locale {name:?}");
        }
        found
    };
    each("strftime", |row| {
        if !set_locale(&row[0]) {
            return Vec::new();
        }
        let field = |index: usize| row[1][index].as_i64().unwrap();
        let at = LocalFields {
            year: field(0),
            month: field(1),
            day: field(2),
            weekday: field(3),
            hours: field(4),
            minutes: field(5),
            seconds: field(6),
            ms: 0,
        };
        let formats = row[2].as_array().unwrap();
        formats.iter().map(|pair| (py::strftime(str(&pair[0]), &at).into(), pair[1].clone())).collect()
    });
}

#[test]
fn the_logic_folder_has_no_widget_code() {
    let widget_crates =
        ["gtk", "gtk4", "gdk", "gdk4", "gsk", "gsk4", "pango", "graphene", "glib", "gio", "adw", "libadwaita"];
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../asb-client/src/logic");
    for file in folder::read_dir_recursive(root).unwrap() {
        let Ok(source) = std::fs::read_to_string(format!("{root}/{file}")) else { continue };
        for line in source.lines().filter(|line| !line.trim_start().starts_with("//")) {
            // `-gtk-icon-filter` is a name in CSS.
            let line = line.replace("-gtk-", "");
            let mut words = line.split(|char: char| !char.is_alphanumeric() && char != '_');
            assert!(!words.any(|word| widget_crates.contains(&word)), "{file}: {line}");
        }
    }
}

/// `==` of `json.loads` values. Each line is what Python 3 gives.
#[test]
fn values_are_equal_as_in_python() {
    let parse = |text: &str| py::json_loads_bytes(text.as_bytes()).unwrap();
    for (a, b, is_equal) in [
        ("1", "1.0", true),
        ("1", "true", true),
        ("0", "false", true),
        ("0", "-0.0", true),
        ("1", "2", false),
        ("1", "\"1\"", false),
        ("null", "false", false),
        ("null", "0", false),
        ("\"\"", "null", false),
        ("[]", "{}", false),
        ("9007199254740992", "9007199254740993", false),
        ("9007199254740992.0", "9007199254740993", false),
        ("9007199254740992", "9007199254740992.0", true),
        ("0.5", "0.50", true),
        ("{\"a\":1,\"b\":[1,{\"c\":null}]}", "{\"b\":[true,{\"c\":null}],\"a\":1.0}", true),
        ("{\"a\":null}", "{\"b\":null}", false),
        ("{\"a\":1}", "{\"a\":1,\"b\":1}", false),
        ("[1,2]", "[2,1]", false),
        ("[1]", "[1,1]", false),
    ] {
        assert_eq!(py::equals(&parse(a), &parse(b)), is_equal, "{a} == {b}");
        assert_eq!(py::equals(&parse(b), &parse(a)), is_equal, "{b} == {a}");
    }
}
