use std::io;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::Serialize;
use serde_json::ser::Formatter;
use serde_json::{Map, Serializer, Value};

use super::json_error::*;
use super::{JsonSyntaxError, Lossless, number};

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

/// `JSON.parse(text)` for JSON of another program that ASB gives back or writes again (the `updatedInput` of a hook, a settings file):
/// `stringify_lossless` and `stringify_pretty_lossless` then write the bytes that Node.js writes, also for a lone surrogate.
pub fn parse_lossless(text: &str) -> Result<Lossless, JsonSyntaxError> {
    Parser { text, bytes: text.as_bytes(), at: 0 }.document().map(Lossless::from_marked)
}

// shortcut: V8 has no depth limit, and here a deeper value is an error. The limit bounds the recursion of `stringify_lossless`, `clone`, and `drop`.
const MAX_DEPTH: usize = 1000;

/// Between the parser or the writer and a `Lossless`, this noncharacter and four hex digits stand for a UTF-16 unit that a Rust text cannot
/// hold, or for the noncharacter itself. No other code sees this form.
const MARKER: char = '\u{fdd0}';

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    #[cold]
    fn fail<T>(&self, fault: Fault) -> Result<T, JsonSyntaxError> {
        Err(JsonSyntaxError::new(self.text, self.at, fault))
    }

    fn document(mut self) -> Result<Value, JsonSyntaxError> {
        let value = self.value(0)?;
        self.skip_space();
        if self.at == self.text.len() { Ok(value) } else { self.fail(AFTER_END) }
    }

    fn peek(&self) -> u8 {
        self.bytes.get(self.at).copied().unwrap_or(0)
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), b' ' | b'\t' | b'\n' | b'\r') {
            self.at += 1;
        }
    }

    fn take(&mut self, byte: u8) -> bool {
        let found = self.peek() == byte;
        self.at += usize::from(found);
        found
    }

    fn word(&mut self, word: &str, value: Value) -> Result<Value, JsonSyntaxError> {
        for byte in word.bytes() {
            if !self.take(byte) {
                return self.fail(Fault::Token);
            }
        }
        Ok(value)
    }

    fn value(&mut self, depth: usize) -> Result<Value, JsonSyntaxError> {
        self.skip_space();
        match self.peek() {
            b'{' | b'[' if depth == MAX_DEPTH => self.fail(Fault::Token),
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            _ => self.scalar(),
        }
    }

    fn scalar(&mut self) -> Result<Value, JsonSyntaxError> {
        match self.peek() {
            b'"' => Ok(Value::String(self.string()?)),
            b't' => self.word("true", Value::Bool(true)),
            b'f' => self.word("false", Value::Bool(false)),
            b'n' => self.word("null", Value::Null),
            _ => self.number(),
        }
    }

    /// A key and its colon. `missing` is the fault when there is no key.
    fn key(&mut self, missing: Fault) -> Result<String, JsonSyntaxError> {
        self.skip_space();
        if self.peek() != b'"' {
            return self.fail(missing);
        }
        let key = self.string()?;
        self.skip_space();
        if self.take(b':') { Ok(key) } else { self.fail(NO_COLON) }
    }

    fn array(&mut self, depth: usize) -> Result<Value, JsonSyntaxError> {
        self.at += 1;
        let mut items = Vec::new();
        self.skip_space();
        if self.take(b']') {
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.skip_space();
            if self.take(b']') {
                return Ok(Value::Array(items));
            }
            if !self.take(b',') {
                return self.fail(NO_COMMA_IN_ARRAY);
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, JsonSyntaxError> {
        self.at += 1;
        let mut map = Map::new();
        let mut has_index = false;
        self.skip_space();
        if self.take(b'}') {
            return Ok(Value::Object(map));
        }
        let mut missing = NO_NAME_OR_END;
        loop {
            let key = self.key(missing)?;
            missing = NO_NAME;
            has_index |= array_index(&key).is_some();
            let value = self.value(depth + 1)?;
            map.insert(key, value);
            self.skip_space();
            if self.take(b'}') {
                break;
            }
            if !self.take(b',') {
                return self.fail(NO_COMMA_IN_OBJECT);
            }
        }
        if has_index {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by_key(|(key, _)| index_rank(key));
            map = entries.into_iter().collect();
        }
        Ok(Value::Object(map))
    }

    fn string(&mut self) -> Result<String, JsonSyntaxError> {
        self.at += 1;
        let mut result = String::new();
        let mut start = self.at;
        loop {
            match self.bytes.get(self.at) {
                Some(b'"') => {
                    self.push_plain(&mut result, start);
                    self.at += 1;
                    return Ok(result);
                }
                Some(b'\\') => {
                    self.push_plain(&mut result, start);
                    self.at += 1;
                    self.escape(&mut result)?;
                    start = self.at;
                }
                None => return self.fail(NO_STRING_END),
                Some(..0x20) => return self.fail(BAD_CONTROL),
                Some(_) => self.at += 1,
            }
        }
    }

    /// Adds the text from `start` to here, which has no escape.
    fn push_plain(&self, result: &mut String, start: usize) {
        let text = &self.text[start..self.at];
        if text.contains(MARKER) {
            result.push_str(&text.replace(MARKER, &marked(MARKER.into())));
        } else {
            result.push_str(text);
        }
    }

    fn escape(&mut self, result: &mut String) -> Result<(), JsonSyntaxError> {
        let char = match self.peek() {
            byte @ (b'"' | b'\\' | b'/') => char::from(byte),
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                self.at += 1;
                let unit = self.hex_unit()?;
                match char::from_u32(unit) {
                    Some(MARKER) => result.push_str(&marked(unit)),
                    Some(char) => result.push(char),
                    None => match self.low_surrogate(unit) {
                        Some(char) => result.push(char),
                        None => result.push_str(&marked(unit)),
                    },
                }
                return Ok(());
            }
            // V8 has its own text only for a character of Latin-1.
            _ => {
                let latin = self.text[self.at..].starts_with(|char| char <= '\u{ff}');
                return self.fail(if latin { BAD_ESCAPE } else { Fault::Token });
            }
        };
        self.at += 1;
        result.push(char);
        Ok(())
    }

    /// The character of a surrogate pair, when the escape of a low surrogate comes next. It reads nothing else.
    fn low_surrogate(&mut self, high: u32) -> Option<char> {
        let start = self.at;
        if high < 0xdc00 && self.bytes[start..].starts_with(b"\\u") {
            self.at += 2;
            if let Ok(low @ 0xdc00..0xe000) = self.hex_unit() {
                return char::from_u32(0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00));
            }
            // Also for a bad escape: the next step of the reader finds it again.
            self.at = start;
        }
        None
    }

    fn hex_unit(&mut self) -> Result<u32, JsonSyntaxError> {
        let mut unit = 0;
        for _ in 0..4 {
            let Some(digit) = char::from(self.peek()).to_digit(16) else { return self.fail(BAD_UNICODE) };
            unit = unit * 16 + digit;
            self.at += 1;
        }
        Ok(unit)
    }

    fn digits(&mut self, missing: Fault) -> Result<(), JsonSyntaxError> {
        if !self.peek().is_ascii_digit() {
            return self.fail(missing);
        }
        while self.peek().is_ascii_digit() {
            self.at += 1;
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Value, JsonSyntaxError> {
        let start = self.at;
        self.take(b'-');
        if !self.take(b'0') {
            self.digits(if self.at > start { NO_NUMBER } else { Fault::Token })?;
        } else if self.peek().is_ascii_digit() {
            return self.fail(Fault::Token);
        }
        let mut whole = true;
        if self.take(b'.') {
            whole = false;
            self.digits(NO_FRACTION)?;
        }
        if matches!(self.peek(), b'e' | b'E') {
            whole = false;
            self.at += 1;
            if matches!(self.peek(), b'+' | b'-') {
                self.at += 1;
            }
            self.digits(NO_EXPONENT)?;
        }
        let text = &self.text[start..self.at];
        // 15 digits are always exact.
        if whole && text.len() <= 15 {
            return text.parse::<i64>().map_or_else(|_| self.fail(Fault::Token), |value| Ok(Value::from(value)));
        }
        text.parse().map_or_else(|_| self.fail(Fault::Token), |value| Ok(number(value)))
    }
}

/// `MARKER` and the four hex digits of a UTF-16 unit.
fn marked(unit: u32) -> String {
    format!("{MARKER}{unit:04x}")
}

/// The value of a key that JavaScript treats as an array index: such keys come first in an object, in number order.
fn array_index(key: &str) -> Option<u32> {
    let first = *key.as_bytes().first()?;
    if !first.is_ascii_digit() || (first == b'0' && key.len() > 1) || key.len() > 10 {
        return None;
    }
    key.parse().ok().filter(|index| *index != u32::MAX)
}

fn index_rank(key: &str) -> u32 {
    array_index(key).unwrap_or(u32::MAX)
}

/// `JSON.stringify(value)` for a value of `parse_lossless`, also with own changes. A lone surrogate is an escape (`\ud83d`), as in Node.js.
pub fn stringify_lossless(value: &Lossless) -> String {
    Writer { out: String::new(), pretty: false }.text_of(&value.to_marked())
}

/// `JSON.stringify(value, null, 2)` for a value of `parse_lossless`, also with own changes.
pub fn stringify_pretty_lossless(value: &Lossless) -> String {
    Writer { out: String::new(), pretty: true }.text_of(&value.to_marked())
}

struct Writer {
    out: String,
    pretty: bool,
}

impl Writer {
    fn text_of(mut self, value: &Value) -> String {
        self.value(value, 0);
        self.out
    }

    fn value(&mut self, value: &Value, depth: usize) {
        match value {
            Value::Null => self.out.push_str("null"),
            Value::Bool(value) => self.out.push_str(if *value { "true" } else { "false" }),
            Value::Number(_) => self.out.push_str(&stringify(value)),
            Value::String(text) => self.string(text),
            Value::Array(items) if items.is_empty() => self.out.push_str("[]"),
            Value::Array(items) => {
                self.out.push('[');
                for (index, item) in items.iter().enumerate() {
                    self.separate(index, depth + 1);
                    self.value(item, depth + 1);
                }
                self.break_line(depth);
                self.out.push(']');
            }
            Value::Object(map) if map.is_empty() => self.out.push_str("{}"),
            Value::Object(map) => {
                self.out.push('{');
                // A map that code built can have its index keys in another order than JavaScript.
                if map.keys().any(|key| array_index(key).is_some()) {
                    let mut entries: Vec<_> = map.iter().collect();
                    entries.sort_by_key(|(key, _)| index_rank(key));
                    self.entries(entries.into_iter(), depth + 1);
                } else {
                    self.entries(map.iter(), depth + 1);
                }
                self.break_line(depth);
                self.out.push('}');
            }
        }
    }

    fn entries<'a>(&mut self, entries: impl Iterator<Item = (&'a String, &'a Value)>, depth: usize) {
        for (index, (key, value)) in entries.enumerate() {
            self.separate(index, depth);
            self.string(key);
            self.out.push_str(if self.pretty { ": " } else { ":" });
            self.value(value, depth);
        }
    }

    fn separate(&mut self, index: usize, depth: usize) {
        if index > 0 {
            self.out.push(',');
        }
        self.break_line(depth);
    }

    fn break_line(&mut self, depth: usize) {
        if self.pretty {
            self.out.push('\n');
            self.out.extend(std::iter::repeat_n("  ", depth));
        }
    }

    fn string(&mut self, text: &str) {
        self.out.push('"');
        let mut parts = text.split(MARKER);
        if !text.contains(MARKER) {
            self.escaped(text);
        } else {
            self.escaped(parts.next().unwrap_or(""));
            for part in parts {
                let (unit, rest) = part.split_at(4);
                if unit == "fdd0" {
                    self.out.push(MARKER);
                } else {
                    self.out.push_str("\\u");
                    self.out.push_str(unit);
                }
                self.escaped(rest);
            }
        }
        self.out.push('"');
    }

    fn escaped(&mut self, text: &str) {
        let mut start = 0;
        for (index, byte) in text.bytes().enumerate() {
            let escape = match byte {
                b'"' => "\\\"",
                b'\\' => "\\\\",
                b'\n' => "\\n",
                b'\r' => "\\r",
                b'\t' => "\\t",
                0x8 => "\\b",
                0xc => "\\f",
                0..0x20 => "",
                _ => continue,
            };
            self.out.push_str(&text[start..index]);
            self.out.push_str(escape);
            if escape.is_empty() {
                self.out.push_str(&format!("\\u{byte:04x}"));
            }
            start = index + 1;
        }
        self.out.push_str(&text[start..]);
    }
}
