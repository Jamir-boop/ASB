use std::fmt;

use super::is_white_space;

/// `MARKER` in `json.rs`. Its four hex digits are always there.
const MARKER: char = '\u{fdd0}';
const MARKER_UNIT: u16 = 0xfdd0;

/// A JavaScript text as UTF-16 units, for a cut that can split an emoji when the result is compared, searched, a key, or sent in JSON.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Units(Vec<u16>);

impl From<&str> for Units {
    fn from(text: &str) -> Self {
        Self(text.encode_utf16().collect())
    }
}

impl From<Vec<u16>> for Units {
    fn from(units: Vec<u16>) -> Self {
        Self(units)
    }
}

impl Units {
    pub fn as_slice(&self) -> &[u16] {
        &self.0
    }

    /// The text of a value or key that the lossless parser made.
    pub(super) fn from_marked(text: &str) -> Self {
        let mut parts = text.split(MARKER);
        let mut units: Vec<u16> = parts.next().unwrap_or("").encode_utf16().collect();
        for part in parts {
            let (unit, rest) = part.split_at(4);
            units.push(u16::from_str_radix(unit, 16).unwrap_or(MARKER_UNIT));
            units.extend(rest.encode_utf16());
        }
        Self(units)
    }

    /// The text for the lossless writer, which writes a lone surrogate as an escape (`\ud83d`).
    pub(super) fn to_marked(&self) -> String {
        let mut text = String::with_capacity(self.0.len());
        for char in char::decode_utf16(self.0.iter().copied()) {
            match char {
                Ok(MARKER) => text.push_str(&format!("{MARKER}{MARKER_UNIT:04x}")),
                Ok(char) => text.push(char),
                Err(error) => text.push_str(&format!("{MARKER}{:04x}", error.unpaired_surrogate())),
            }
        }
        text
    }

    /// The text with U+FFFD for each lone surrogate, as Node writes it in UTF-8.
    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.0)
    }

    /// `text.length`
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// `!text`
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `text.slice(start, end)`
    pub fn slice(&self, start: isize, end: Option<isize>) -> Self {
        let length = self.len();
        let index = |value: isize| {
            if value < 0 { length.saturating_sub(value.unsigned_abs()) } else { length.min(value.unsigned_abs()) }
        };
        let (start, end) = (index(start), end.map_or(length, index));
        Self(self.0.get(start..end).unwrap_or_default().to_vec())
    }

    /// `text.trim()`
    pub fn trim(&self) -> Self {
        let is_text = |unit: &u16| !char::from_u32(u32::from(*unit)).is_some_and(is_white_space);
        let start = self.0.iter().position(is_text).unwrap_or(0);
        let end = self.0.iter().rposition(is_text).map_or(0, |last| last + 1);
        Self(self.0[start..end].to_vec())
    }

    /// `before + text + after`
    pub fn between(&self, before: &str, after: &str) -> Self {
        Self(before.encode_utf16().chain(self.0.iter().copied()).chain(after.encode_utf16()).collect())
    }

    /// `text.replaceAll(from, to)`, where `from` is not empty.
    pub fn replace_all(&self, from: &str, to: &str) -> Self {
        let from: Vec<u16> = from.encode_utf16().collect();
        let mut units = Vec::with_capacity(self.len());
        let mut at = 0;
        while at < self.len() {
            if self.0[at..].starts_with(&from) {
                units.extend(to.encode_utf16());
                at += from.len();
            } else {
                units.push(self.0[at]);
                at += 1;
            }
        }
        Self(units)
    }

    /// `text.toLowerCase()`
    pub fn to_lower_case(&self) -> Self {
        let mut units = Vec::with_capacity(self.len());
        let mut text = String::new();
        for char in char::decode_utf16(self.0.iter().copied()) {
            match char {
                Ok(char) => text.push(char),
                Err(error) => {
                    units.extend(std::mem::take(&mut text).to_lowercase().encode_utf16());
                    units.push(error.unpaired_surrogate());
                }
            }
        }
        units.extend(text.to_lowercase().encode_utf16());
        Self(units)
    }

    /// `text.includes(this)`. Half an emoji also matches another emoji with the same half.
    pub fn is_in(&self, text: &str) -> bool {
        self.is_empty() || Self::from(text).0.windows(self.len()).any(|units| units == self.0)
    }

    /// `text.startsWith(this)`
    pub fn is_start_of(&self, text: &str) -> bool {
        Self::from(text).0.starts_with(&self.0)
    }

    /// `text.endsWith(this)`
    pub fn is_end_of(&self, text: &str) -> bool {
        Self::from(text).0.ends_with(&self.0)
    }

    /// `text.isWellFormed()`
    pub fn is_well_formed(&self) -> bool {
        char::decode_utf16(self.0.iter().copied()).all(|char| char.is_ok())
    }

    /// `encodeURIComponent(text)`
    pub fn encode_uri_component(&self) -> Result<String, UriMalformed> {
        let text = String::from_utf16(&self.0).map_err(|_| UriMalformed)?;
        let mut result = String::with_capacity(text.len());
        for byte in text.bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                result.push(char::from(byte));
            } else {
                result.push_str(&format!("%{byte:02X}"));
            }
        }
        Ok(result)
    }
}

/// `encodeURIComponent` refused a lone surrogate (a `URIError` in the baseline).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UriMalformed;

impl fmt::Display for UriMalformed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("URI malformed")
    }
}

impl std::error::Error for UriMalformed {}
