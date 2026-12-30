//! The JSON reader of the board.

use asb_board::logic::py;

/// A value below 1,000 others is `null`, and the text around it stays (D-03).
#[test]
fn json_loads_of_a_deep_value() {
    let nested = |count: usize| "[".repeat(count) + &"]".repeat(count);
    assert_eq!(py::json_dumps(&py::json_loads(&nested(1000)).unwrap()), nested(1000));
    let cut = "[".repeat(1000) + "null" + &"]".repeat(1000);
    assert_eq!(py::json_dumps(&py::json_loads(&nested(1001)).unwrap()), cut);
    assert_eq!(py::json_dumps(&py::json_loads(&nested(9998)).unwrap()), cut);
    let around = py::json_loads(&format!(r#"{{"deep": {}, "error": "text"}}"#, nested(5000))).unwrap();
    assert_eq!(around["error"], "text");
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
