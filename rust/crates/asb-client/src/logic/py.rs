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
//! | `time.localtime(ms / 1000)`, `datetime.fromtimestamp(ms / 1000)` | `cards::times::local_time(ms)`, `time::datetime_at(ms)`: not `js::local_fields` |

pub mod locale;
mod printable;
pub mod time;

use std::borrow::Cow;

use asb_core::js::{self, LocalFields};
use serde_json::{Map, Number, Value};

/// `round(value)`: a half goes to the even number. Python refuses NaN and the infinities, and that is for the caller.
pub fn round_half_even(value: f64) -> i64 {
    value.round_ties_even() as i64
}

/// `round(value, digits)`
pub fn round_digits(value: f64, digits: usize) -> f64 {
    format!("{value:.digits$}").parse().unwrap_or(value)
}

/// `a // b` of floats. `(a / b).floor()` is wrong, because the division rounds: `1.0 // 0.1` is 9. Python refuses a zero as `b`, and that is
/// for the caller.
pub fn floor_div(a: f64, b: f64) -> f64 {
    floor_div_rem(a, b).0
}

/// `a % b` of floats: the result has the sign of `b`, also a zero, which `rem_euclid` does not do.
pub fn floor_rem(a: f64, b: f64) -> f64 {
    floor_div_rem(a, b).1
}

fn floor_div_rem(a: f64, b: f64) -> (f64, f64) {
    let mut rest = a % b;
    let mut quotient = (a - rest) / b;
    if rest == 0.0 {
        rest = 0f64.copysign(b);
    } else if (rest < 0.0) != (b < 0.0) {
        rest += b;
        quotient -= 1.0;
    }
    if quotient == 0.0 {
        return (0f64.copysign(a / b), rest);
    }
    // The quotient is a whole number, except for the error of the division.
    let whole = quotient.floor();
    (if quotient - whole > 0.5 { whole + 1.0 } else { whole }, rest)
}

/// `f"{value:g}"`, which is also `f"{value:.6g}"`.
pub fn format_general(value: f64) -> String {
    if !value.is_finite() {
        return non_finite_text(value).into();
    }
    let scientific = format!("{value:.5e}");
    let (mantissa, exponent) = split_exponent(&scientific);
    if (-4..6).contains(&exponent) {
        without_end_zeros(&format!("{value:.*}", (5 - exponent) as usize)).into()
    } else {
        with_exponent(without_end_zeros(mantissa), exponent)
    }
}

/// `repr(value)`, which is also `str(value)`, `f"{value}"`, and the text in JSON.
pub fn float_text(value: f64) -> String {
    if !value.is_finite() {
        return non_finite_text(value).into();
    }
    let shortest = format!("{value:e}");
    let decimals = split_exponent(&shortest).0.bytes().filter(u8::is_ascii_digit).count() - 1;
    // Of two equally near texts Python takes the one with the even digit, and std does not. Some powers of two do not read back from it.
    let even = format!("{value:.decimals$e}");
    let (mantissa, exponent) = split_exponent(if even.parse() == Ok(value) { &even } else { &shortest });
    if (-4..16).contains(&exponent) {
        format!("{value:.*}", (decimals as i32 - exponent).max(1) as usize)
    } else {
        with_exponent(mantissa, exponent)
    }
}

fn non_finite_text(value: f64) -> &'static str {
    if value.is_nan() {
        "nan"
    } else if value > 0.0 {
        "inf"
    } else {
        "-inf"
    }
}

fn split_exponent(text: &str) -> (&str, i32) {
    let (mantissa, exponent) = text.split_once('e').unwrap_or((text, "0"));
    (mantissa, exponent.parse().unwrap_or(0))
}

fn with_exponent(mantissa: &str, exponent: i32) -> String {
    format!("{mantissa}e{}{:02}", if exponent < 0 { '-' } else { '+' }, exponent.abs())
}

fn without_end_zeros(text: &str) -> &str {
    if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { text }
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

/// The key of the object that stands for a number of [`json_loads`] that a `serde_json` number cannot hold: `NaN`, an infinity, or an integer
/// above 64 bits. Its value is the text that `json.dumps` writes.
///
/// If the source itself has this key, [`json_loads`] adds one more U+FDD0 at its end, and the writers take it away ([`source_key`]).
const NUMBER_KEY: &str = "\u{fdd0}number";

fn special_number(value: &Value) -> Option<&str> {
    value.as_object().filter(|map| map.len() == 1)?.get(NUMBER_KEY)?.as_str()
}

fn is_number_key_of_source(key: &str) -> bool {
    key.trim_end_matches(MARKER) == NUMBER_KEY
}

/// The key of an object as the source has it
fn source_key(key: &str) -> &str {
    key.strip_suffix(MARKER).filter(|key| is_number_key_of_source(key)).unwrap_or(key)
}

fn special_number_value(text: &str) -> Value {
    Value::Object(Map::from_iter([(NUMBER_KEY.to_owned(), text.into())]))
}

/// `float(value)` of an `int` or a `float`. A bool and each other type are `None`.
pub fn float_of(value: &Value) -> Option<f64> {
    special_number(value).map_or_else(|| value.as_f64(), |text| text.parse().ok())
}

/// `type(value) is int`, for a value of [`json_loads`]: `js::parse` makes `1` of `1.0`.
pub fn is_int(value: &Value) -> bool {
    match special_number(value) {
        Some(text) => text.ends_with(|char: char| char.is_ascii_digit()),
        None => value.is_i64() || value.is_u64(),
    }
}

/// `a == b` of two JSON values: `1`, `1.0`, and `true` are equal, and the order of the keys does not count.
pub fn equals(a: &Value, b: &Value) -> bool {
    if let (Value::Number(a), Value::Number(b)) = (a, b)
        && a == b
    {
        return true;
    }
    let number = |value: &Value| value.as_bool().map(f64::from).or_else(|| float_of(value));
    match (number(a), number(b)) {
        // Two integers can differ and have the same float.
        (Some(a_float), Some(b_float)) => match (integer(a), integer(b)) {
            (Some(a), Some(b)) => a == b,
            _ => a_float == b_float,
        },
        (None, None) => match (a, b) {
            (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equals(a, b)),
            (Value::Object(a), Value::Object(b)) => equal_maps(a, b),
            _ => a == b,
        },
        _ => false,
    }
}

/// [`equals`] of two objects
pub fn equal_maps(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    a.len() == b.len() && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| equals(a, b)))
}

/// The exact value of an integer, a bool, or a float with a whole number, in decimal digits
fn integer(value: &Value) -> Option<String> {
    match value {
        Value::Bool(value) => Some(i32::from(*value).to_string()),
        _ if is_int(value) => Some(special_number(value).map_or_else(|| value.to_string(), str::to_owned)),
        _ => float_of(value).filter(|value| value.fract() == 0.0).map(|value| format!("{:.0}", value + 0.0)),
    }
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
    match special_number(value) {
        Some("NaN") => return "nan".into(),
        Some("Infinity") => return "inf".into(),
        Some("-Infinity") => return "-inf".into(),
        Some(digits) => return digits.into(),
        None => {}
    }
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => json_number(number),
        Value::String(text) => repr_text(text),
        Value::Array(items) => format!("[{}]", items.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => {
            let entries: Vec<_> =
                map.iter().map(|(key, value)| format!("{}: {}", repr_text(source_key(key)), repr(value))).collect();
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

/// The text of `Path.read_text(encoding="utf-8")` for the bytes of a file, or the text of the `UnicodeDecodeError`. The port also uses it
/// where Python reads the charset of the locale or the ANSI code page of Windows (D-31): ASB writes only ASCII into these files.
pub fn read_text(bytes: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| utf8_error(bytes, 0, error))?;
    Ok(universal_newlines(text.into()))
}

/// The error of `str::from_utf8(&bytes[from..])` as the text of Python.
fn utf8_error(bytes: &[u8], from: usize, error: std::str::Utf8Error) -> String {
    let start = from + error.valid_up_to();
    let (length, reason) = match error.error_len() {
        None => (bytes.len() - start, "unexpected end of data"),
        Some(length) if matches!(bytes[start], 0xc2..=0xf4) => (length, "invalid continuation byte"),
        Some(length) => (length, "invalid start byte"),
    };
    decode_error("utf-8", &bytes[start..start + length], start, reason)
}

/// `str(error)` of a `UnicodeDecodeError`
fn decode_error(codec: &str, bad: &[u8], start: usize, reason: &str) -> String {
    let place = match bad {
        [byte] => format!("byte 0x{byte:02x} in position {start}"),
        _ => format!("bytes in position {start}-{}", start + bad.len() - 1),
    };
    format!("'{codec}' codec can't decode {place}: {reason}")
}

fn universal_newlines(text: String) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// `json.loads(text)`, or the text of its error as in Python 3.13. Compared with `js::parse`: `1.0` stays a float, and the keys stay in their
/// order. A lone surrogate is U+FFFD. `NaN`, an infinity, and an integer above 64 bits are objects for `as_f64`, `as_i64`, and `is_null`:
/// [`float_of`], [`is_int`], [`truthy`], [`repr`], and [`json_dumps`] know them.
///
/// Use the lossless form for JSON that ASB sends or writes again, for example the usage export.
pub fn json_loads(text: &str) -> Result<Value, String> {
    JsonReader { text, at: 0, lossless: false }.text_document()
}

/// `json.loads(text)` for JSON that ASB sends or writes again: [`json_dumps_lossless`] and [`json_dumps_compact_lossless`] then write the bytes
/// of Python, also for a lone surrogate.
///
/// A text of the value has a marker where the source has a lone surrogate or U+FDD0 (see `MARKER`), so do not compare, cut, or show such a
/// text; ASCII texts and keys are as in [`json_loads`]. A value that is too deep is an error and not `null`, so ASB never writes less than it read.
pub fn json_loads_lossless(text: &str) -> Result<Value, String> {
    JsonReader { text: &mark(text), at: 0, lossless: true }.text_document()
}

/// `json.loads(bytes)`: UTF-8, UTF-16, or UTF-32, with or without a byte order mark. The error of bad bytes is the one of Python too: the
/// tray prints it.
pub fn json_loads_bytes(bytes: &[u8]) -> Result<Value, String> {
    read_json_bytes(bytes, false)
}

/// [`json_loads_bytes`] in the form of [`json_loads_lossless`]
pub fn json_loads_bytes_lossless(bytes: &[u8]) -> Result<Value, String> {
    read_json_bytes(bytes, true)
}

/// In a lossless text, this noncharacter and four hex digits stand for a lone surrogate, which a Rust text cannot hold, or for the
/// noncharacter itself. `js::parse_lossless` has the same form.
const MARKER: char = '\u{fdd0}';

fn marked(unit: u32) -> String {
    format!("{MARKER}{unit:04x}")
}

/// The code points that Python has for a text of [`json_loads_lossless`]: U+FDD0 and the four hex digits after it are one lone surrogate.
pub fn code_points(text: &str) -> Vec<u32> {
    let mut parts = text.split(MARKER);
    let mut points: Vec<u32> = parts.next().unwrap_or("").chars().map(u32::from).collect();
    for part in parts {
        let unit = part.get(..4).and_then(|unit| u32::from_str_radix(unit, 16).ok());
        let unit = unit.filter(|unit| matches!(unit, 0xd800..0xe000 | 0xfdd0));
        points.push(unit.unwrap_or(0xfdd0));
        points.extend(part[if unit.is_some() { 4 } else { 0 }..].chars().map(u32::from));
    }
    points
}

fn mark(text: &str) -> Cow<'_, str> {
    if text.contains(MARKER) { text.replace(MARKER, &marked(MARKER.into())).into() } else { text.into() }
}

fn mark_char(char: char, lossless: bool) -> String {
    if lossless && char == MARKER { marked(char.into()) } else { char.into() }
}

fn lone_surrogate(unit: u32, lossless: bool) -> String {
    if lossless { marked(unit) } else { '\u{fffd}'.into() }
}

fn read_json_bytes(bytes: &[u8], lossless: bool) -> Result<Value, String> {
    let text = decode_json_bytes(bytes, lossless)?;
    JsonReader { text: &text, at: 0, lossless }.document()
}

fn decode_json_bytes(bytes: &[u8], lossless: bool) -> Result<String, String> {
    let (mark, width, big_endian) = match bytes {
        [0, 0, 0xfe, 0xff, ..] => (4, 4, true),
        [0xff, 0xfe, 0, 0, ..] => (4, 4, false),
        [0xfe, 0xff, ..] => (2, 2, true),
        [0xff, 0xfe, ..] => (2, 2, false),
        // Python removes this mark first, so the places in an error do not count it.
        [0xef, 0xbb, 0xbf, rest @ ..] => return decode_utf8_with_surrogates(rest, lossless),
        [0, 0, _, _, ..] => (0, 4, true),
        [0, _, _, _, ..] | [0, _] => (0, 2, true),
        [_, 0, 0, 0, ..] => (0, 4, false),
        [_, 0, _, _, ..] | [_, 0] => (0, 2, false),
        _ => return decode_utf8_with_surrogates(bytes, lossless),
    };
    let codec = format!("utf-{}-{}", 8 * width, if big_endian { "be" } else { "le" });
    let units = bytes[mark..].chunks_exact(width);
    let cut = units.remainder();
    let codes = units.map(|unit| {
        let add = |code: u32, byte: &u8| code << 8 | u32::from(*byte);
        if big_endian { unit.iter().fold(0, add) } else { unit.iter().rev().fold(0, add) }
    });
    let mut text = String::new();
    if width == 2 {
        for char in char::decode_utf16(codes.map(|code| code as u16)) {
            text.push_str(&match char {
                Ok(char) => mark_char(char, lossless),
                Err(lone) => lone_surrogate(lone.unpaired_surrogate().into(), lossless),
            });
        }
    } else {
        for (index, code) in codes.enumerate() {
            text.push_str(&match (code, char::from_u32(code)) {
                (_, Some(char)) => mark_char(char, lossless),
                (0xd800..0xe000, None) => lone_surrogate(code, lossless),
                _ => {
                    let start = mark + index * width;
                    let reason = "code point not in range(0x110000)";
                    return Err(decode_error(&codec, &bytes[start..start + width], start, reason));
                }
            });
        }
    }
    if cut.is_empty() { Ok(text) } else { Err(decode_error(&codec, cut, bytes.len() - cut.len(), "truncated data")) }
}

/// Python reads the three bytes of a surrogate here, which UTF-8 does not allow.
fn decode_utf8_with_surrogates(bytes: &[u8], lossless: bool) -> Result<String, String> {
    let mut result = String::new();
    let mut at = 0;
    loop {
        let (good, error) = match std::str::from_utf8(&bytes[at..]) {
            Ok(good) => (good, None),
            Err(error) => (std::str::from_utf8(&bytes[at..at + error.valid_up_to()]).unwrap_or(""), Some(error)),
        };
        result.push_str(&if lossless { mark(good) } else { good.into() });
        let Some(error) = error else { return Ok(result) };
        let [0xed, high @ 0xa0..=0xbf, low @ 0x80..=0xbf, ..] = bytes[at + good.len()..] else {
            return Err(utf8_error(bytes, at, error));
        };
        result.push_str(&lone_surrogate(0xd000 | u32::from(high & 0x3f) << 6 | u32::from(low & 0x3f), lossless));
        at += good.len() + 3;
    }
}

/// The deepest value that ASB keeps, as in `js::parse`. The limit also bounds the recursion of `json_dumps`, `repr`, `clone`, and `drop`.
// shortcut: Python keeps a deeper value, and here it is `null` (`json_loads`) or an error (`json_loads_lossless`); upgrade if ASB gets one.
const MAX_JSON_DEPTH: usize = 1000;
/// Python 3.13 refuses a text that is deeper than this.
const MAX_PYTHON_DEPTH: usize = 9998;
/// The digits of the longest integer that Python reads, with the zeros at its start.
pub const MAX_INTEGER_DIGITS: usize = 4300;

/// The error of Python for an integer with more digits.
pub fn too_many_digits(count: usize) -> String {
    format!(
        "Exceeds the limit ({MAX_INTEGER_DIGITS} digits) for integer string conversion: value has {count} digits; use \
         sys.set_int_max_str_digits() to increase the limit"
    )
}

/// An array or object that the reader has not closed. An object has the key of its next value.
enum OpenContainer {
    Array(Vec<Value>),
    Object(Map<String, Value>, String),
}

struct JsonReader<'a> {
    text: &'a str,
    at: usize,
    lossless: bool,
}

impl JsonReader<'_> {
    /// Python checks the byte order mark only for a text, not for bytes.
    fn text_document(self) -> Result<Value, String> {
        if self.text.starts_with('\u{feff}') {
            return self.fail("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0);
        }
        self.document()
    }

    fn document(mut self) -> Result<Value, String> {
        self.skip_space();
        let value = self.value()?;
        self.skip_space();
        if self.at == self.text.len() { Ok(value) } else { self.fail("Extra data", self.at) }
    }

    fn fail<T>(&self, message: &str, at: usize) -> Result<T, String> {
        // The four digits of a marker are not in the source.
        let length = |text: &str| char_len(text) - if self.lossless { 4 * text.matches(MARKER).count() } else { 0 };
        let before = &self.text[..at];
        let line = before.matches('\n').count() + 1;
        let column = length(before.rsplit('\n').next().unwrap_or("")) + 1;
        Err(format!("{message}: line {line} column {column} (char {})", length(before)))
    }

    /// The byte at a place, or 0 after the end.
    fn byte(&self, at: usize) -> u8 {
        self.text.as_bytes().get(at).copied().unwrap_or(0)
    }

    fn skip_space(&mut self) {
        while matches!(self.byte(self.at), b' ' | b'\t' | b'\n' | b'\r') {
            self.at += 1;
        }
    }

    fn take(&mut self, byte: u8) -> bool {
        let found = self.byte(self.at) == byte;
        self.at += usize::from(found);
        found
    }

    /// A value with all its content, without recursion: the text can be deeper than the stack of a thread allows.
    fn value(&mut self) -> Result<Value, String> {
        let max_depth = if self.lossless { MAX_JSON_DEPTH } else { MAX_PYTHON_DEPTH };
        let keep = |depth: usize, container: Value| if depth < MAX_JSON_DEPTH { container } else { Value::Null };
        let mut open: Vec<OpenContainer> = Vec::new();
        loop {
            let byte = self.byte(self.at);
            let mut value = match byte {
                b'[' | b'{' => {
                    let (end, name) = if byte == b'[' { (b']', "array") } else { (b'}', "object") };
                    if open.len() == max_depth {
                        return Err(format!(
                            "maximum recursion depth exceeded while decoding a JSON {name} from a unicode string"
                        ));
                    }
                    self.at += 1;
                    self.skip_space();
                    let is_empty = self.take(end);
                    if !is_empty {
                        open.push(match byte {
                            b'[' => OpenContainer::Array(Vec::new()),
                            _ => OpenContainer::Object(Map::new(), self.key()?),
                        });
                        continue;
                    }
                    keep(open.len(), if byte == b'[' { Vec::<Value>::new().into() } else { Map::new().into() })
                }
                b'"' => Value::String(self.string()?),
                _ => self.word().map_or_else(|| self.number(), Ok)?,
            };
            // The value is complete: close the containers that end here, and go to the next value.
            loop {
                let is_last = match open.last_mut() {
                    None => return Ok(value),
                    Some(OpenContainer::Array(items)) => {
                        items.push(value);
                        self.is_last(b']', "Illegal trailing comma before end of array")?
                    }
                    Some(OpenContainer::Object(map, key)) => {
                        map.insert(std::mem::take(key), value);
                        let is_last = self.is_last(b'}', "Illegal trailing comma before end of object")?;
                        if !is_last {
                            *key = self.key()?;
                        }
                        is_last
                    }
                };
                if !is_last {
                    break;
                }
                let container = match open.pop() {
                    Some(OpenContainer::Array(items)) => items.into(),
                    Some(OpenContainer::Object(map, _)) => map.into(),
                    None => Value::Null,
                };
                value = keep(open.len(), container);
            }
        }
    }

    fn word(&mut self) -> Option<Value> {
        let rest = &self.text[self.at..];
        let words = ["null", "true", "false", "NaN", "Infinity", "-Infinity"];
        let word = words.into_iter().find(|word| rest.starts_with(word))?;
        self.at += word.len();
        Some(match word {
            "null" => Value::Null,
            "true" | "false" => Value::Bool(word == "true"),
            _ => special_number_value(word),
        })
    }

    /// A key and its colon, up to the start of the value.
    fn key(&mut self) -> Result<String, String> {
        if self.byte(self.at) != b'"' {
            return self.fail("Expecting property name enclosed in double quotes", self.at);
        }
        let mut key = self.string()?;
        if is_number_key_of_source(&key) {
            key.push(MARKER);
        }
        self.skip_space();
        if !self.take(b':') {
            return self.fail("Expecting ':' delimiter", self.at);
        }
        self.skip_space();
        Ok(key)
    }

    /// After an item: `true` at the end of the list or object, `false` at the start of the next item.
    fn is_last(&mut self, end: u8, trailing_comma: &str) -> Result<bool, String> {
        self.skip_space();
        if self.take(end) {
            return Ok(true);
        }
        let comma = self.at;
        if !self.take(b',') {
            return self.fail("Expecting ',' delimiter", comma);
        }
        self.skip_space();
        if self.byte(self.at) == end { self.fail(trailing_comma, comma) } else { Ok(false) }
    }

    fn string(&mut self) -> Result<String, String> {
        let begin = self.at;
        let unterminated = "Unterminated string starting at";
        self.at += 1;
        let mut result = String::new();
        loop {
            let rest = &self.text[self.at..];
            let Some(length) = rest.find(|char: char| matches!(char, '"' | '\\' | '\0'..='\u{1f}')) else {
                return self.fail(unterminated, begin);
            };
            result.push_str(&rest[..length]);
            self.at += length;
            match self.byte(self.at) {
                b'"' => {
                    self.at += 1;
                    return Ok(result);
                }
                b'\\' if self.at + 1 == self.text.len() => return self.fail(unterminated, begin),
                b'\\' => self.escape(&mut result)?,
                _ => return self.fail("Invalid control character at", self.at),
            }
        }
    }

    fn escape(&mut self, result: &mut String) -> Result<(), String> {
        let char = match self.byte(self.at + 1) {
            byte @ (b'"' | b'\\' | b'/') => char::from(byte),
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => return self.unicode_escape(result),
            _ => return self.fail("Invalid \\escape", self.at),
        };
        self.at += 2;
        result.push(char);
        Ok(())
    }

    fn unicode_escape(&mut self, result: &mut String) -> Result<(), String> {
        let unit = self.escape_unit()?;
        if let Some(char) = char::from_u32(unit) {
            result.push_str(&mark_char(char, self.lossless));
            return Ok(());
        }
        if unit < 0xdc00 && self.text[self.at..].starts_with("\\u") {
            let after_first = self.at;
            let low = self.escape_unit()?;
            if matches!(low, 0xdc00..0xe000) {
                result.extend(char::from_u32(0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00)));
                return Ok(());
            }
            self.at = after_first;
        }
        result.push_str(&lone_surrogate(unit, self.lossless));
        Ok(())
    }

    /// The number of `\uXXXX`. As in Python, one more character must come after it.
    fn escape_unit(&mut self) -> Result<u32, String> {
        let digits = self.at + 2..self.at + 6;
        let unit = self
            .text
            .get(digits.clone())
            .filter(|text| digits.end < self.text.len() && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|text| u32::from_str_radix(text, 16).ok());
        let Some(unit) = unit else { return self.fail("Invalid \\uXXXX escape", self.at + 1) };
        self.at = digits.end;
        Ok(unit)
    }

    fn number(&mut self) -> Result<Value, String> {
        let start = self.at;
        let digits = |mut at: usize| {
            while self.byte(at).is_ascii_digit() {
                at += 1;
            }
            at
        };
        let first = start + usize::from(self.byte(start) == b'-');
        let whole_end = if self.byte(first) == b'0' { first + 1 } else { digits(first) };
        if whole_end == first {
            return self.fail("Expecting value", start);
        }
        let mut end = whole_end;
        if self.byte(end) == b'.' && self.byte(end + 1).is_ascii_digit() {
            end = digits(end + 1);
        }
        if matches!(self.byte(end), b'e' | b'E') {
            let exponent = end + 1 + usize::from(matches!(self.byte(end + 1), b'+' | b'-'));
            if digits(exponent) > exponent {
                end = digits(exponent);
            }
        }
        self.at = end;
        let text = &self.text[start..end];
        if end == whole_end {
            if let Ok(value) = text.parse::<i64>() {
                return Ok(value.into());
            }
            if let Ok(value) = text.parse::<u64>() {
                return Ok(value.into());
            }
            let count = whole_end - first;
            if count > MAX_INTEGER_DIGITS {
                return Err(too_many_digits(count));
            }
            return Ok(special_number_value(text));
        }
        let value: f64 = text.parse().unwrap_or(f64::NAN);
        Ok(if value.is_finite() {
            value.into()
        } else {
            special_number_value(if value > 0.0 { "Infinity" } else { "-Infinity" })
        })
    }
}

/// `json.dumps(value)`, and what `json.dump(value, stream)` writes.
pub fn json_dumps(value: &Value) -> String {
    JsonWriter { out: String::new(), comma: ", ", colon: ": ", lossless: false }.text_of(value)
}

/// `json.dumps(value, separators=(",", ":"))`
pub fn json_dumps_compact(value: &Value) -> String {
    JsonWriter { out: String::new(), comma: ",", colon: ":", lossless: false }.text_of(value)
}

/// `json.dumps(value)` for a value of [`json_loads_lossless`], also with own changes.
pub fn json_dumps_lossless(value: &Value) -> String {
    JsonWriter { out: String::new(), comma: ", ", colon: ": ", lossless: true }.text_of(value)
}

/// `json.dumps(value, separators=(",", ":"))` for a value of [`json_loads_lossless`], also with own changes.
pub fn json_dumps_compact_lossless(value: &Value) -> String {
    JsonWriter { out: String::new(), comma: ",", colon: ":", lossless: true }.text_of(value)
}

struct JsonWriter {
    out: String,
    comma: &'static str,
    colon: &'static str,
    lossless: bool,
}

impl JsonWriter {
    fn text_of(mut self, value: &Value) -> String {
        self.value(value);
        self.out
    }

    fn value(&mut self, value: &Value) {
        if let Some(text) = special_number(value) {
            self.out.push_str(text);
            return;
        }
        match value {
            Value::Null => self.out.push_str("null"),
            Value::Bool(value) => self.out.push_str(if *value { "true" } else { "false" }),
            Value::Number(number) => self.out.push_str(&json_number(number)),
            Value::String(text) => self.string(text),
            Value::Array(items) => {
                self.out.push('[');
                for (index, item) in items.iter().enumerate() {
                    self.out.push_str(if index > 0 { self.comma } else { "" });
                    self.value(item);
                }
                self.out.push(']');
            }
            Value::Object(map) => {
                self.out.push('{');
                for (index, (key, value)) in map.iter().enumerate() {
                    self.out.push_str(if index > 0 { self.comma } else { "" });
                    self.string(source_key(key));
                    self.out.push_str(self.colon);
                    self.value(value);
                }
                self.out.push('}');
            }
        }
    }

    fn string(&mut self, text: &str) {
        self.out.push('"');
        for (index, part) in text.split(MARKER).enumerate() {
            // The digits after a marker are the digits of the escape. A marker with no such digits is a text that ASB added itself.
            let is_marked = || {
                part.get(..4).is_some_and(|unit| matches!(u32::from_str_radix(unit, 16), Ok(0xd800..0xe000 | 0xfdd0)))
            };
            if index > 0 {
                self.out.push_str(if self.lossless && is_marked() { "\\u" } else { "\\ufdd0" });
            }
            self.escaped(part);
        }
        self.out.push('"');
    }

    fn escaped(&mut self, text: &str) {
        for char in text.chars() {
            match char {
                '"' => self.out.push_str("\\\""),
                '\\' => self.out.push_str("\\\\"),
                '\n' => self.out.push_str("\\n"),
                '\r' => self.out.push_str("\\r"),
                '\t' => self.out.push_str("\\t"),
                '\u{8}' => self.out.push_str("\\b"),
                '\u{c}' => self.out.push_str("\\f"),
                ' '..='~' => self.out.push(char),
                _ => {
                    for unit in char.encode_utf16(&mut [0; 2]) {
                        self.out.push_str(&format!("\\u{unit:04x}"));
                    }
                }
            }
        }
    }
}

fn json_number(number: &Number) -> String {
    match number.as_f64() {
        Some(value) if number.is_f64() => float_text(value),
        _ => number.to_string(),
    }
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
