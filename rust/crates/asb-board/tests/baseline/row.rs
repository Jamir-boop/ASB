use asb_board::logic::row::{Row, RowRead};
use serde_json::{Value, json};

fn row(value: Value) -> Row {
    let Value::Object(row) = value else { panic!("not an object") };
    row
}

#[test]
fn row_reads_take_each_type_and_a_missing_key() {
    let row = row(json!({
        "text": "é", "empty": "", "one": 1, "half": 0.5, "zero": 0, "zeroFloat": 0.0, "yes": true, "no": false, "null": null,
        "list": [0], "emptyList": [], "object": {"a": 0}, "emptyObject": {}
    }));
    let expected = [
        ("text", "é", true, None),
        ("empty", "", false, None),
        ("one", "", true, Some(1.0)),
        ("half", "", true, Some(0.5)),
        ("zero", "", false, Some(0.0)),
        ("zeroFloat", "", false, Some(0.0)),
        ("yes", "", true, None),
        ("no", "", false, None),
        ("null", "", false, None),
        ("list", "", true, None),
        ("emptyList", "", false, None),
        ("object", "", true, None),
        ("emptyObject", "", false, None),
        ("missing", "", false, None),
    ];
    for (key, text, truthy, millis) in expected {
        assert_eq!((row.text(key), row.truthy(key), row.millis(key)), (text, truthy, millis), "{key}");
    }
}
