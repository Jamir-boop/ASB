use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;

use serde_json::Value;

use super::number::non_finite_of;
use super::number_text;

/// `text.length`: UTF-16 units.
pub fn utf16_len(text: &str) -> usize {
    if text.is_ascii() {
        return text.len();
    }
    text.chars().map(char::len_utf16).sum()
}

/// `a < b`, and the order of `list.sort()`: by UTF-16 units, where an emoji comes before U+E000 to U+FFFF.
pub fn utf16_compare(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `text.slice(start, end)`. A cut inside a surrogate pair gives U+FFFD, as Node writes a lone surrogate in UTF-8.
pub fn utf16_slice(text: &str, start: isize, end: Option<isize>) -> Cow<'_, str> {
    let length = utf16_len(text);
    let index = |value: isize| {
        if value < 0 { length.saturating_sub(value.unsigned_abs()) } else { length.min(value.unsigned_abs()) }
    };
    let (start, end) = (index(start), end.map_or(length, index));
    if start >= end {
        return Cow::Borrowed("");
    }
    if length == text.len() {
        return Cow::Borrowed(&text[start..end]);
    }
    let mut result = String::new();
    let mut at = 0;
    for char in text.chars() {
        let next = at + char.len_utf16();
        if start <= at && next <= end {
            result.push(char);
        } else if start < next && at < end {
            result.push('\u{fffd}');
        }
        at = next;
        if at >= end {
            break;
        }
    }
    Cow::Owned(result)
}

/// The class `\s`, and the characters that `trim` removes. Unlike `char::is_whitespace`, it has U+FEFF and not U+0085.
pub fn is_white_space(char: char) -> bool {
    char == '\u{feff}' || (char != '\u{85}' && char.is_whitespace())
}

/// `text.trim()`
pub fn trim(text: &str) -> &str {
    text.trim_matches(is_white_space)
}

/// `text.replace(/\s+/g, ' ')`
pub fn collapse_white_space(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut in_space = false;
    for char in text.chars() {
        let space = is_white_space(char);
        if !space {
            result.push(char);
        } else if !in_space {
            result.push(' ');
        }
        in_space = space;
    }
    result
}

/// `String(value)` or `Number(value)` refused an object (a `TypeError` in the baseline).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoPrimitive;

impl fmt::Display for NoPrimitive {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Cannot convert object to primitive value")
    }
}

impl std::error::Error for NoPrimitive {}

/// Refuses an object with an own key `toString`, also inside a list: a JSON value is no function, so JavaScript has nothing to call there. An
/// own `valueOf` alone changes nothing.
pub(super) fn to_primitive(value: &Value) -> Result<&Value, NoPrimitive> {
    match value {
        Value::Object(map) if map.contains_key("toString") => Err(NoPrimitive),
        Value::Array(items) => items.iter().try_for_each(|item| to_primitive(item).map(drop)).map(|()| value),
        _ => Ok(value),
    }
}

/// `String(value)` of a value that can be an object of another program: an error where the baseline throws.
pub fn try_string_of(value: &Value) -> Result<Cow<'_, str>, NoPrimitive> {
    to_primitive(value).map(string_of)
}

/// `String(value)`. A missing value (`undefined`) is for the caller. `try_string_of` is for a value where the baseline can throw.
pub fn string_of(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => Cow::Borrowed(text),
        Value::Null => Cow::Borrowed("null"),
        Value::Bool(true) => Cow::Borrowed("true"),
        Value::Bool(false) => Cow::Borrowed("false"),
        Value::Number(number) => Cow::Owned(number_text(number.as_f64().unwrap_or(f64::NAN))),
        Value::Array(items) => {
            let texts: Vec<_> =
                items.iter().map(|item| if item.is_null() { Cow::Borrowed("") } else { string_of(item) }).collect();
            Cow::Owned(texts.join(","))
        }
        Value::Object(_) => {
            non_finite_of(value).map_or(Cow::Borrowed("[object Object]"), |number| Cow::Owned(number_text(number)))
        }
    }
}

/// `util.inspect(text)`, as Node.js shows a refused text in its own errors. It shows at most 10,000 units; the words about the rest are not here.
pub(crate) fn inspect_text(text: &str) -> String {
    let quoted = |line: &str| {
        let quote = if !line.contains('\'') {
            '\''
        } else if !line.contains('"') {
            '"'
        } else if !line.contains('`') && !line.contains("${") {
            '`'
        } else {
            '\''
        };
        let mut result = String::from(quote);
        for char in line.chars() {
            match char {
                '\'' if quote == '\'' => result.push_str("\\'"),
                '\\' => result.push_str("\\\\"),
                '\u{8}' => result.push_str("\\b"),
                '\t' => result.push_str("\\t"),
                '\n' => result.push_str("\\n"),
                '\u{c}' => result.push_str("\\f"),
                '\r' => result.push_str("\\r"),
                char if char.is_control() => result.push_str(&format!("\\x{:02X}", u32::from(char))),
                char => result.push(char),
            }
        }
        result.push(quote);
        result
    };
    let text = &*utf16_slice(text, 0, Some(10_000));
    // A long text has one part for each line, each with its own quote.
    if utf16_len(text) <= 76 {
        return quoted(text);
    }
    text.split_inclusive('\n').map(quoted).collect::<Vec<_>>().join(" +\n  ")
}

/// `Boolean(value)`
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => !non_finite_of(value).is_some_and(f64::is_nan),
    }
}
