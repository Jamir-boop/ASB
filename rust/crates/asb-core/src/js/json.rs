use std::io;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::Serialize;
use serde_json::ser::Formatter;
use serde_json::{Serializer, Value};

use super::number;

/// The JSON of another program for a reader. Claude Code cuts names in half emojis, and `serde_json` refuses such a text: here each half is U+FFFD.
/// A whole number is an integer (see `js::number`).
pub fn parse(text: &str) -> Result<Value, serde_json::Error> {
    // Each escape is one match, so the `ud83d` behind an escaped backslash is normal text. Group 1 is a complete emoji, and group 2 is a half.
    static ESCAPE: LazyLock<Regex> = LazyLock::new(|| {
        let pattern =
            r"(?s)\\(?:(u[dD][89abAB][0-9a-fA-F]{2}\\u[dD][c-fC-F][0-9a-fA-F]{2})|(u[dD][89a-fA-F][0-9a-fA-F]{2})|.)";
        Regex::new(pattern).expect("a constant pattern")
    });
    let mut value =
        parse_strict(text).or_else(|error| {
            if !text.contains("\\u") {
                return Err(error);
            }
            let repaired = ESCAPE.replace_all(text, |escape: &Captures| {
                if escape.get(2).is_some() { "\\ufffd".to_owned() } else { escape[0].to_owned() }
            });
            parse_strict(&repaired)
        })?;
    make_whole(&mut value);
    Ok(value)
}

/// JSON that ASB writes again to a file of another app: a text that `serde_json` cannot read exactly is an error.
pub fn parse_strict(text: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(text)
}

fn make_whole(value: &mut Value) {
    match value {
        Value::Number(float) if float.is_f64() => *value = number(float.as_f64().unwrap_or(f64::NAN)),
        Value::Array(items) => items.iter_mut().for_each(make_whole),
        Value::Object(map) => map.values_mut().for_each(make_whole),
        _ => {}
    }
}

struct WholeNumbers;

impl Formatter for WholeNumbers {
    /// `1` for `1.0`
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        write!(writer, "{value}")
    }
}

/// `JSON.stringify(value)`
pub fn stringify<T: Serialize + ?Sized>(value: &T) -> String {
    let mut text = Vec::new();
    value.serialize(&mut Serializer::with_formatter(&mut text, WholeNumbers)).expect("a value with text keys");
    String::from_utf8(text).expect("JSON is UTF-8")
}

/// `JSON.stringify(value, null, 2)`
pub fn stringify_pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("a value with text keys")
}
