use serde_json::Value;

use super::{string_of, trim};

const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

/// A JSON number: a whole number up to 2^53 is an integer, so `1` and `1.0` are equal. NaN and an infinity are `null`.
pub fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= MAX_EXACT_INTEGER {
        return Value::from(value as i64);
    }
    Value::from(value)
}

/// `value && typeof value === 'object'`
pub fn is_object(value: &Value) -> bool {
    value.is_array() || value.is_object()
}

/// `Number(text)`: NaN when the text is not a number, 0 when it is empty.
pub fn parse_number(text: &str) -> f64 {
    let text = trim(text);
    if text.is_empty() {
        return 0.0;
    }
    // Rust also reads `inf` and `nan`, which are no numbers here.
    if !text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')) {
        return f64::NAN;
    }
    text.parse().unwrap_or(f64::NAN)
}

/// `Number.parseInt(text, 10)`: NaN when the text does not start with a number.
pub fn parse_int(text: &str) -> f64 {
    let text = trim(text);
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let digits = &unsigned[..unsigned.bytes().take_while(u8::is_ascii_digit).count()];
    let value: f64 = digits.parse().unwrap_or(f64::NAN);
    if text.starts_with('-') { -value } else { value }
}

/// `Number(value)`. A missing value is for the caller.
pub fn number_of(value: &Value) -> f64 {
    match value {
        Value::Null | Value::Bool(false) => 0.0,
        Value::Bool(true) => 1.0,
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => parse_number(text),
        Value::Array(_) => parse_number(&string_of(value)),
        Value::Object(_) => f64::NAN,
    }
}
