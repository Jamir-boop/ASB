use serde_json::{Map, Number, Value};

use super::{NoPrimitive, string_of, to_primitive, trim};

const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

/// A JSON number as JavaScript holds it: whole numbers up to 2^53 compare equal for `1`, `1.0`, and `1e0`.
///
/// `Infinity` (`JSON.parse('1e400')`, or a REAL of SQLite) and NaN are no `serde_json` numbers, and `null` would be 0 in `number_of`. They are an
/// object with the one key `NON_FINITE_KEY`: `number_of`, `string_of`, `truthy`, and `stringify` know it, and `as_f64`, `as_i64`, `as_str`, and
/// `is_null` refuse it, as a check for a finite number does in JavaScript. But `is_object` of `serde_json` is true for it: use `js::is_object`.
pub fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= MAX_EXACT_INTEGER {
        return Value::from(value as i64);
    }
    Number::from_f64(value).map_or_else(|| non_finite(value), Value::Number)
}

const NON_FINITE_KEY: &str = "\u{fdd0}Infinity";

fn non_finite(value: f64) -> Value {
    let sign = if value.is_nan() { 0.0 } else { value.signum() };
    Value::Object(Map::from_iter([(NON_FINITE_KEY.to_owned(), Value::from(sign))]))
}

/// The infinity or NaN that `number` put in a value. The sign is a float here, and `number` holds a whole number as an integer, so a JSON text gives
/// such an object only with this key and a number that is not whole or is above 2^53 (D-15 of the allowed differences).
pub(super) fn non_finite_of(value: &Value) -> Option<f64> {
    let map = value.as_object().filter(|map| map.len() == 1)?;
    let sign = map.get(NON_FINITE_KEY).filter(|sign| sign.is_f64())?.as_f64()?;
    Some(if sign == 0.0 { f64::NAN } else { sign * f64::INFINITY })
}

/// `value && typeof value === 'object'`
pub fn is_object(value: &Value) -> bool {
    value.is_array() || value.is_object() && non_finite_of(value).is_none()
}

/// `String(value)` of a number.
pub fn number_text(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if value.fract() == 0.0 && value.abs() <= MAX_EXACT_INTEGER {
        return (value as i64).to_string();
    }
    // The shortest digits that read back as the same number. serde_json and V8 take the even digit of two equally near ones, and
    // the formatter of std does not.
    let text = Number::from_f64(value.abs()).map_or_else(String::new, |number| number.to_string());
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all_digits = format!("{whole}{fraction}");
    let digits = all_digits.trim_start_matches('0');
    // The number is 0.<digits> * 10^point.
    let point = whole.len() as i32 - (all_digits.len() - digits.len()) as i32 + exponent.parse::<i32>().unwrap_or(0);
    let digits = digits.trim_end_matches('0');
    let count = digits.len() as i32;
    let sign = if value < 0.0 { "-" } else { "" };
    if count <= point && point <= 21 {
        format!("{sign}{digits}{}", "0".repeat((point - count) as usize))
    } else if 0 < point && point <= 21 {
        let (whole, fraction) = digits.split_at(point as usize);
        format!("{sign}{whole}.{fraction}")
    } else if -6 < point && point <= 0 {
        format!("{sign}0.{}{digits}", "0".repeat(-point as usize))
    } else {
        let (first, rest) = digits.split_at(1);
        let dot = if rest.is_empty() { "" } else { "." };
        let plus = if point > 0 { "+" } else { "-" };
        format!("{sign}{first}{dot}{rest}e{plus}{}", (point - 1).abs())
    }
}

/// `Number(text)`: NaN when the text is not a number, 0 when it is empty.
pub fn parse_number(text: &str) -> f64 {
    let text = trim(text);
    if text.is_empty() {
        return 0.0;
    }
    if let Some(prefix) = text.get(..2) {
        let radix = match prefix {
            "0x" | "0X" => 16,
            "0o" | "0O" => 8,
            "0b" | "0B" => 2,
            _ => 10,
        };
        if radix != 10 {
            return radix_number(&text[2..], radix);
        }
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if unsigned == "Infinity" {
        return if text.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    // Rust also reads `inf` and `nan`, which JavaScript does not.
    if !unsigned.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')) {
        return f64::NAN;
    }
    text.parse().unwrap_or(f64::NAN)
}

fn radix_number(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    // Digits past 120 bits only matter for the rounding: one sticky bit stands for them.
    let (mut value, mut scale, mut sticky) = (0u128, 0i32, false);
    for char in digits.chars() {
        let Some(digit) = char.to_digit(radix) else { return f64::NAN };
        if value >> 120 == 0 {
            value = value * u128::from(radix) + u128::from(digit);
        } else {
            scale += radix.ilog2() as i32;
            sticky |= digit != 0;
        }
    }
    (value | u128::from(sticky)) as f64 * 2f64.powi(scale)
}

/// `Number.parseInt(text, 10)`: NaN when the text does not start with a number.
pub fn parse_int(text: &str) -> f64 {
    let text = trim(text);
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let digits = &unsigned[..unsigned.bytes().take_while(u8::is_ascii_digit).count()];
    let value: f64 = digits.parse().unwrap_or(f64::NAN);
    if text.starts_with('-') { -value } else { value }
}

/// `Number(value)` of a value that can be an object of another program: see `try_string_of`.
pub fn try_number_of(value: &Value) -> Result<f64, NoPrimitive> {
    to_primitive(value).map(number_of)
}

/// `Number(value)`. A missing value (`undefined`) is NaN in JavaScript, and that is for the caller.
/// `try_number_of` is for a value where the baseline can throw.
pub fn number_of(value: &Value) -> f64 {
    match value {
        Value::Null | Value::Bool(false) => 0.0,
        Value::Bool(true) => 1.0,
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => parse_number(text),
        Value::Array(_) => parse_number(&string_of(value)),
        Value::Object(_) => non_finite_of(value).unwrap_or(f64::NAN),
    }
}
