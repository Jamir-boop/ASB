//! Small rules for the texts and the numbers of the board.

pub mod time;

use std::borrow::Cow;

use asb_core::js::{self, LocalFields};
use serde_json::Value;

/// A half goes to the even number.
pub fn round_half_even(value: f64) -> i64 {
    value.round_ties_even() as i64
}

/// At most four decimals, for a size in CSS and the axis of a chart.
pub fn format_general(value: f64) -> String {
    ((value * 1e4).round() / 1e4).to_string()
}

/// A `,` between the thousands of a decimal number
pub fn group_thousands(number: &str) -> String {
    let end = number.find('.').unwrap_or(number.len());
    let mut result = String::with_capacity(number.len() + end / 3);
    for (index, char) in number.char_indices() {
        if index > 0 && index < end && (end - index).is_multiple_of(3) && !result.ends_with('-') {
            result.push(',');
        }
        result.push(char);
    }
    result
}

/// The count of the characters
pub fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// The text up to this count of characters
pub fn first_chars(text: &str, count: usize) -> &str {
    text.char_indices().nth(count).map_or(text, |(end, _)| &text[..end])
}

/// The words with one space between them
pub fn split_whitespace_join(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first letter large and the others small
pub fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    let first: String = chars.next().into_iter().flat_map(char::to_uppercase).collect();
    first + &chars.as_str().to_lowercase()
}

/// The JSON of a reply or a program: a bad character, also half an emoji (`\ud83d`), is U+FFFD and no error.
pub fn json_of_bytes(bytes: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    js::parse(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()
}

/// `js::parse` makes `1` of `1.0`.
pub fn is_int(value: &Value) -> bool {
    value.is_i64() || value.is_u64()
}

/// The truth value of a JSON value: an empty list and an empty object are false, unlike in JavaScript.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => js::truthy(value),
    }
}

/// A text as it is, nothing for `null`, and the JSON of each other value. For a missing key, give `&Value::Null`.
pub fn str_of(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => text.into(),
        Value::Null => "".into(),
        _ => value.to_string().into(),
    }
}

// No used crate has this function. The wide one gives the right text also in a locale that is not UTF-8.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn wcsftime(out: *mut libc::wchar_t, size: usize, format: *const libc::wchar_t, time: *const libc::tm) -> usize;
}

/// The C function `strftime` for an ASCII format, in the locale of the process. `gtk::init` sets that locale from the environment; before it the
/// texts are English. `%Z`, `%z`, `%j`, `%U`, and `%W` do not work, because `at` does not have their values.
pub fn strftime(format: &str, at: &LocalFields) -> String {
    let format: Vec<libc::wchar_t> = format.bytes().chain([0]).map(libc::wchar_t::from).collect();
    let mut out = [0; 512];
    // A zero is a valid value for each field of `tm`; the format ends with 0; and the call gets the length of `out`.
    #[allow(unsafe_code)]
    let length = unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        time.tm_year = at.year as i32 - 1900;
        time.tm_mon = at.month as i32;
        time.tm_mday = at.day as i32;
        time.tm_wday = at.weekday as i32;
        time.tm_hour = at.hours as i32;
        time.tm_min = at.minutes as i32;
        time.tm_sec = at.seconds as i32;
        wcsftime(out.as_mut_ptr(), out.len(), format.as_ptr(), &time)
    };
    wide_text(&out[..length])
}

#[cfg(windows)]
fn wide_text(units: &[libc::wchar_t]) -> String {
    String::from_utf16_lossy(units)
}

#[cfg(not(windows))]
fn wide_text(units: &[libc::wchar_t]) -> String {
    units.iter().filter_map(|unit| char::from_u32(*unit as u32)).collect()
}
