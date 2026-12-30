//! The JSON reader of the board.

use asb_board::logic::py;

/// A value below 1,000 others is `null`, and the text around it stays.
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
