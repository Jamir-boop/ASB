use std::borrow::Cow;
use std::cmp::Ordering;

use serde_json::Value;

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

/// `text.slice(start, end)` in UTF-16 units. A character that the cut goes through is not in the result.
pub fn utf16_slice(text: &str, start: isize, end: Option<isize>) -> &str {
    let length = utf16_len(text);
    let index = |value: isize| {
        if value < 0 { length.saturating_sub(value.unsigned_abs()) } else { length.min(value.unsigned_abs()) }
    };
    let (start, end) = (index(start), end.map_or(length, index));
    let (mut at, mut first, mut last) = (0, text.len(), 0);
    for (byte, char) in text.char_indices() {
        if at >= start {
            first = first.min(byte);
        }
        at += char.len_utf16();
        if at <= end {
            last = byte + char.len_utf8();
        }
    }
    text.get(first..last).unwrap_or_default()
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

/// `String(value)`. A missing value (`undefined`) is for the caller.
pub fn string_of(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => Cow::Borrowed(text),
        Value::Null => Cow::Borrowed("null"),
        Value::Bool(true) => Cow::Borrowed("true"),
        Value::Bool(false) => Cow::Borrowed("false"),
        Value::Number(number) => Cow::Owned(number.to_string()),
        Value::Array(items) => {
            let texts: Vec<_> =
                items.iter().map(|item| if item.is_null() { Cow::Borrowed("") } else { string_of(item) }).collect();
            Cow::Owned(texts.join(","))
        }
        Value::Object(_) => Cow::Borrowed("[object Object]"),
    }
}

/// `Boolean(value)`
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}
