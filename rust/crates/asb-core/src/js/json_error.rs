use std::fmt;

use super::{utf16_len, utf16_slice};

/// `JSON.parse` refused the text: a `SyntaxError` with the text of V8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonSyntaxError {
    /// The place of the fault, in UTF-16 units.
    pub position: usize,
    message: String,
}

impl fmt::Display for JsonSyntaxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for JsonSyntaxError {}

/// What V8 says about a fault. The place of the fault goes behind each text of `At`.
#[derive(Clone, Copy)]
pub(super) enum Fault {
    /// The character at the fault, or the end of the text, cannot stand there.
    Token,
    At(&'static str),
}

pub(super) const NO_NAME_OR_END: Fault = Fault::At("Expected property name or '}' in JSON");
pub(super) const NO_NAME: Fault = Fault::At("Expected double-quoted property name in JSON");
pub(super) const NO_COLON: Fault = Fault::At("Expected ':' after property name in JSON");
pub(super) const NO_COMMA_IN_ARRAY: Fault = Fault::At("Expected ',' or ']' after array element in JSON");
pub(super) const NO_COMMA_IN_OBJECT: Fault = Fault::At("Expected ',' or '}' after property value in JSON");
pub(super) const AFTER_END: Fault = Fault::At("Unexpected non-whitespace character after JSON");
pub(super) const NO_NUMBER: Fault = Fault::At("No number after minus sign in JSON");
pub(super) const NO_FRACTION: Fault = Fault::At("Unterminated fractional number in JSON");
pub(super) const NO_EXPONENT: Fault = Fault::At("Exponent part is missing a number in JSON");
pub(super) const NO_STRING_END: Fault = Fault::At("Unterminated string in JSON");
pub(super) const BAD_CONTROL: Fault = Fault::At("Bad control character in string literal in JSON");
pub(super) const BAD_ESCAPE: Fault = Fault::At("Bad escaped character in JSON");
pub(super) const BAD_UNICODE: Fault = Fault::At("Bad Unicode escape in JSON");

/// V8 shows at most so many units before and after the fault.
const CONTEXT: usize = 10;

impl JsonSyntaxError {
    /// `at` is the byte of the fault in `text`.
    pub(super) fn new(text: &str, at: usize, fault: Fault) -> Self {
        let before = &text[..at];
        let position = utf16_len(before);
        let with_place = |what: &str| {
            // A `\r\n` is one line break. JSON has no others.
            let is_break = |&(index, byte): &(usize, u8)| {
                byte == b'\n' || (byte == b'\r' && before.as_bytes().get(index + 1) != Some(&b'\n'))
            };
            let breaks = before.bytes().enumerate().filter(is_break).count();
            let line_start = before.rfind(['\r', '\n']).map_or(0, |index| index + 1);
            let column = utf16_len(&before[line_start..]) + 1;
            format!("{what} at position {position} (line {} column {column})", breaks + 1)
        };
        let message = match (fault, text[at..].chars().next()) {
            (Fault::At(what), _) => with_place(what),
            (Fault::Token, None) => "Unexpected end of JSON input".to_owned(),
            (Fault::Token, Some('-' | '0'..='9')) => with_place("Unexpected number in JSON"),
            (Fault::Token, Some('"')) => with_place("Unexpected string in JSON"),
            // The text of a JavaScript value that is no JSON.
            _ if matches!(text, "undefined" | "NaN" | "Infinity" | "[object Object]") => {
                format!("\"{text}\" is not valid JSON")
            }
            (Fault::Token, Some(token)) => {
                format!("Unexpected token '{}', {} is not valid JSON", first_unit(token), context(text, position))
            }
        };
        Self { position, message }
    }
}

/// The first UTF-16 unit of a character. One half of a surrogate pair is no character of its own.
pub(crate) fn first_unit(char: char) -> char {
    if char.len_utf16() == 1 { char } else { '\u{fffd}' }
}

/// The text around the fault, in quotes, with `...` where V8 cuts it.
fn context(text: &str, position: usize) -> String {
    let length = utf16_len(text);
    let (start, end) = (position.saturating_sub(CONTEXT), position + CONTEXT);
    if length <= 2 * CONTEXT {
        return format!("\"{text}\"");
    }
    let shown = utf16_slice(text, start as isize, Some(end.min(length) as isize));
    let before = if position < CONTEXT { "" } else { "..." };
    let after = if position < CONTEXT || end < length { "..." } else { "" };
    format!("{before}\"{shown}\"{after}")
}
