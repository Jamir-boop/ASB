//! Checks that a TUI input field shows a typed text as one input, also when the TUI folded the paste into placeholders
//! (port of `src/kitty-paste.mjs`).

use std::sync::LazyLock;

use regex::Regex;

use crate::js::{self, Units};

// A long paste can display several adjacent placeholders followed by a plain tail.
// agy shows `[Pasted text #1 +12 lines]`; mcode shows `[paste #1 +24 lines]` and `[paste #1 2048 chars]`.
// `\s` of JavaScript also has U+FEFF, and `\s` of the regex crate also has U+0085.
static PASTED_CHUNK: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = r"^S*\[(?:PastedS+text|paste)S+#[0-9]+S+(?:([0-9]+)S+chars?|\+([0-9]+)S+lines?)\]";
    let spaces = |count: &str| format!(r"[\s\u{{feff}}--\u{{85}}]{count}");
    let pattern = pattern.replace("S*", &spaces("*")).replace("S+", &spaces("+"));
    Regex::new(&pattern).expect("a fixed pattern")
});
static MORE_LINES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^↑[\s\u{feff}--\u{85}]*[0-9]+[\s\u{feff}--\u{85}]+more[\s\u{feff}--\u{85}]+lines?$")
        .expect("a fixed pattern")
});
const PASTE_CHUNK_LIMIT: usize = 2048;
const LINE_FEED: u16 = 0x0a;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn is_ignored(char: char) -> bool {
    js::is_white_space(char) || matches!(char, '│' | '┃' | '>' | '›' | '❯')
}

pub fn collapse(text: &str) -> String {
    text.chars().filter(|char| !is_ignored(*char)).collect()
}

/// `collapse` of UTF-16 units: each ignored character is one unit.
fn collapse_units(units: &[u16]) -> Vec<u16> {
    units.iter().copied().filter(|unit| !char::from_u32(u32::from(*unit)).is_some_and(is_ignored)).collect()
}

fn units_of(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// Whether the field lines (`zone`) show `text` as one input: the complete text, its end under an `↑ N more lines` head,
/// or paste placeholders whose line or character counts fit the text, followed by a plain tail that ends the text.
///
/// Give `js::Units` for a text from JSON of another program or a phone: a lone surrogate is never equal to a U+FFFD on the screen.
pub fn typed_as_one(text: impl Into<Units>, zone: &[&str]) -> bool {
    let text = text.into();
    let text = text.as_slice();
    let flat = collapse_units(text);
    let joined = units_of(&collapse(&zone.concat()));
    if joined.is_empty() {
        return false;
    }
    if flat == joined {
        return true;
    }
    if zone.first().is_some_and(|line| MORE_LINES.is_match(line)) {
        let tail = units_of(&collapse(&zone[1..].concat()));
        return !tail.is_empty() && flat.ends_with(&tail);
    }

    let field = zone.join("\n");
    let mut rest = field.as_str();
    // JavaScript numbers: a sum of many large counts is not exact, and it has no overflow.
    let (mut chunks, mut chars, mut lines) = (0.0, 0.0, 0.0);
    while let Some(token) = PASTED_CHUNK.captures(rest) {
        let count_of = |index| token.get(index).map(|digits| js::parse_number(digits.as_str()));
        let (char_count, line_count) = (count_of(1), count_of(2));
        let count = char_count.or(line_count).unwrap_or(0.0);
        if !(1.0..=MAX_SAFE_INTEGER).contains(&count) {
            return false;
        }
        if char_count.is_some() {
            chars += count
        } else {
            lines += count
        }
        chunks += 1.0;
        rest = &rest[token[0].len()..];
    }
    if chunks == 0.0 {
        return false;
    }
    let tail = units_of(&collapse(rest));
    let raw = rest.replace('\n', ""); // Screen wraps do not add characters to the paste.
    if lines > 0.0 {
        let tail_lines = if tail.is_empty() { 0 } else { js::trim(rest).split('\n').count() };
        return js::utf16_len(&raw) <= PASTE_CHUNK_LIMIT
            && flat.ends_with(&tail)
            && (lines + tail_lines as f64 - (text.iter().filter(|unit| **unit == LINE_FEED).count() + 1) as f64).abs()
                <= chunks;
    }

    // The counter can be UTF-16 code units, Go runes, or UTF-8 bytes. Slice at a boundary in the same unit.
    let matches = |size: usize, raw_size: usize, offset: &dyn Fn(usize) -> Option<usize>| {
        // A count above the size of the text has no offset, and `as` keeps it above.
        let (from, to) = ((chars - chunks).max(0.0) as usize, (chars + chunks).min(size as f64) as usize);
        chars + raw_size as f64 + chunks >= size as f64
            && (from..=to).any(|count| offset(count).is_some_and(|at| collapse_units(&text[at..]) == tail))
    };
    // The start of each character in units and in bytes, and the end. A lone surrogate has 3 bytes, as U+FFFD.
    let (mut unit_offsets, mut byte_offsets) = (vec![0], vec![0]);
    let (mut units, mut bytes) = (0, 0);
    for char in char::decode_utf16(text.iter().copied()) {
        units += char.as_ref().map_or(1, |char| char.len_utf16());
        bytes += char.map_or(3, char::len_utf8);
        unit_offsets.push(units);
        byte_offsets.push(bytes);
    }
    matches(units, js::utf16_len(&raw), &Some)
        || matches(unit_offsets.len() - 1, raw.chars().count(), &|count| unit_offsets.get(count).copied())
        || matches(bytes, raw.len(), &|count| byte_offsets.binary_search(&count).ok().map(|index| unit_offsets[index]))
}
