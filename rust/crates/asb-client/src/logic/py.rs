//! The Python semantics that the baseline board depends on. The expected values of the tests come from Python.
//!
//! These rules are equal in Rust, so they have no function here:
//!
//! | Python | Rust |
//! |---|---|
//! | `f"{x:.1f}"` of a finite number | `format!("{x:.1}")`: both round the exact value, a tie to the even digit |
//! | `a // b`, `a % b` of integers with `b > 0` | `a.div_euclid(b)`, `a.rem_euclid(b)` |
//! | `a < b` of texts, `sorted(list)` | `a < b`, `list.sort()`: by code point, and not `js::utf16_compare` |
//! | `sorted(list, key=key, reverse=True)` | `list.sort_by(\|a, b\| key(b).cmp(&key(a)))`: equal items keep their order, so no `reverse()` |
//! | `text.lstrip()`, `text.rstrip()` | `text.trim_start_matches(is_space)`, `text.trim_end_matches(is_space)` |
//! | `\s`, `\w` in a pattern | `[\s\x1c-\x1f]`, `[\p{L}\p{N}_]`; `.` is equal, `\d` is equal for ASCII, `\w` knows some newer letters and digits than Python 3.13, and `$` also matches before a last `\n` |
//! | `time.localtime(ms / 1000)`, `datetime.fromtimestamp(ms / 1000)` | `time::local_time(ms)` |

pub mod locale;
mod printable;
pub mod time;

use std::borrow::Cow;

use asb_core::js::{self, LocalFields};
use serde_json::Value;

/// `round(value)`: a half goes to the even number. Python refuses NaN and the infinities, and that is for the caller.
pub fn round_half_even(value: f64) -> i64 {
    value.round_ties_even() as i64
}

/// At most four decimals, for a size in CSS and the axis of a chart.
pub fn format_general(value: f64) -> String {
    ((value * 1e4).round() / 1e4).to_string()
}

/// The `,` of a number format: `group_thousands(&n.to_string())` is `f"{n:,}"`, and `group_thousands(&format!("{x:.2}"))` is `f"{x:,.2f}"`.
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

/// `len(text)`
pub fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// `text[:count]`
pub fn first_chars(text: &str, count: usize) -> &str {
    text.char_indices().nth(count).map_or(text, |(end, _)| &text[..end])
}

/// `char.isspace()`: the characters of `strip()`, `split()`, and `\s`.
pub fn is_space(char: char) -> bool {
    char.is_whitespace() || matches!(char, '\u{1c}'..='\u{1f}')
}

/// `text.strip()`
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// `text.split()`
pub fn split(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_space).filter(|word| !word.is_empty())
}

/// `" ".join(text.split())`
pub fn split_whitespace_join(text: &str) -> String {
    split(text).collect::<Vec<_>>().join(" ")
}

/// `text.casefold()`
pub fn casefold(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for char in text.chars() {
        match char {
            'ı' => result.push(char),
            'ẞ' => result.push_str("ss"),
            // A letter that is newer than the Unicode of Python.
            _ if !is_printable(char) => result.push(char),
            // Cherokee folds to its older capital letters.
            '\u{13a0}'..='\u{13fd}' | '\u{ab70}'..='\u{abbf}' => result.extend(char.to_uppercase()),
            _ => result.extend(char.to_uppercase().flat_map(char::to_lowercase)),
        }
    }
    result
}

/// `text.lower()`
pub fn lower(text: &str) -> String {
    // Only the sigma depends on the characters around it: on their class, which is another one for some characters in the older Unicode of
    // Python. Each of them gets a stand-in of the right class, which has no lower form.
    let stand_in = |char| match char {
        '\u{295}' => 'a',
        '\u{1171e}' => '\u{301}',
        // A character that is newer than that Unicode has no case there, and it ends the word.
        _ if !is_printable(char) && !is_format(char) => ' ',
        _ => char,
    };
    let lowered = text.chars().map(stand_in).collect::<String>().to_lowercase();
    let mut lowered = lowered.chars();
    let mut result = String::with_capacity(text.len());
    for char in text.chars() {
        let same_class = stand_in(char);
        let small = lowered.by_ref().take(same_class.to_lowercase().count());
        if same_class == char {
            result.extend(small);
        } else {
            small.for_each(drop);
            result.push(char);
        }
    }
    result
}

/// `text.capitalize()`
pub fn capitalize(text: &str) -> String {
    let Some(first) = text.chars().next() else { return String::new() };
    let first_lower = lower(&text[..first.len_utf8()]).len();
    title_case(first) + &lower(text)[first_lower..]
}

/// The format characters (Cf). They are not printable, and a word goes on after them.
fn is_format(char: char) -> bool {
    matches!(
        char,
        '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{890}' | '\u{891}' | '\u{8e2}'
            | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

// shortcut: `char::to_titlecase` is not stable; use it for the known letters when it is.
fn title_case(char: char) -> String {
    let mut upper = char.to_uppercase();
    match char {
        '\u{10d0}'..='\u{10ff}' => char.into(),
        'Ǆ'..='ǆ' => "ǅ".into(),
        'Ǉ'..='ǉ' => "ǈ".into(),
        'Ǌ'..='ǌ' => "ǋ".into(),
        'Ǳ'..='ǳ' => "ǲ".into(),
        // Greek letters with a small iota below: the iota stays below.
        '\u{1f80}'..='\u{1faf}' => char::from_u32(u32::from(char) | 8).unwrap_or(char).into(),
        'ᾳ' | 'ᾼ' => "ᾼ".into(),
        'ῃ' | 'ῌ' => "ῌ".into(),
        'ῳ' | 'ῼ' => "ῼ".into(),
        'ᾲ' | 'ᾴ' | 'ᾷ' | 'ῂ' | 'ῄ' | 'ῇ' | 'ῲ' | 'ῴ' | 'ῷ' => {
            upper.map(|char| if char == 'Ι' { '\u{345}' } else { char }).collect()
        }
        'ß' | 'և' | '\u{fb00}'..='\u{fb17}' => {
            upper.next().into_iter().chain(upper.flat_map(char::to_lowercase)).collect()
        }
        // The letter or its capital letter is newer than the Unicode of Python.
        _ if !(is_printable(char) && upper.clone().all(is_printable)) => char.into(),
        _ => upper.collect(),
    }
}

/// `char.isprintable()` of Python 3.13. A character that is newer than its Unicode 15.1 is not printable.
pub fn is_printable(char: char) -> bool {
    // An odd number of changes comes before a printable character.
    printable::CHANGES.partition_point(|change| *change <= u32::from(char)) % 2 == 1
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

/// `str(value)`, which is also `f"{value}"`. A missing key is `None`: give `&Value::Null`.
pub fn str_of(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => Cow::Borrowed(text),
        _ => Cow::Owned(repr(value)),
    }
}

/// `repr(value)`
pub fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => repr_text(text),
        Value::Array(items) => format!("[{}]", items.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => {
            let entries: Vec<_> =
                map.iter().map(|(key, value)| format!("{}: {}", repr_text(key), repr(value))).collect();
            format!("{{{}}}", entries.join(", "))
        }
    }
}

/// `repr(text)`, as in the text of a `KeyError` or an `OSError`.
pub fn repr_text(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut result = String::from(quote);
    for char in text.chars() {
        match char {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            _ if char == quote => result.extend(['\\', char]),
            _ if is_printable(char) => result.push(char),
            _ => match u32::from(char) {
                code @ ..0x100 => result.push_str(&format!("\\x{code:02x}")),
                code @ ..0x10000 => result.push_str(&format!("\\u{code:04x}")),
                code => result.push_str(&format!("\\U{code:08x}")),
            },
        }
    }
    result.push(quote);
    result
}

// No used crate has this function. Python also uses the wide one, so the text is right in a locale that is not UTF-8.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn wcsftime(out: *mut libc::wchar_t, size: usize, format: *const libc::wchar_t, time: *const libc::tm) -> usize;
}

/// `time.strftime(format, at)` for an ASCII format, in the locale of the process. `gtk::init` sets that locale from the environment, as in
/// the baseline; before it the texts are English. `%Z`, `%z`, `%j`, `%U`, and `%W` do not work, because `at` does not have their values.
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
