//! Checks that a TUI input field shows a typed text as one input, also when the TUI folded the paste into placeholders.

use std::iter;
use std::sync::LazyLock;

use regex::Regex;

use crate::js;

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
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn is_ignored(char: char) -> bool {
    js::is_white_space(char) || matches!(char, '│' | '┃' | '>' | '›' | '❯')
}

pub fn collapse(text: &str) -> String {
    text.chars().filter(|char| !is_ignored(*char)).collect()
}

/// Whether the field lines (`zone`) show `text` as one input: the complete text, its end under an `↑ N more lines` head,
/// or paste placeholders whose line or character counts fit the text, followed by a plain tail that ends the text.
pub fn typed_as_one(text: &str, zone: &[&str]) -> bool {
    let flat = collapse(text);
    let joined = collapse(&zone.concat());
    if joined.is_empty() {
        return false;
    }
    if flat == joined {
        return true;
    }
    if zone.first().is_some_and(|line| MORE_LINES.is_match(line)) {
        let tail = collapse(&zone[1..].concat());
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
    let tail = collapse(rest);
    let raw = rest.replace('\n', ""); // Screen wraps do not add characters to the paste.
    if lines > 0.0 {
        let tail_lines = if tail.is_empty() { 0 } else { js::trim(rest).split('\n').count() };
        return js::utf16_len(&raw) <= PASTE_CHUNK_LIMIT
            && flat.ends_with(&tail)
            && (lines + tail_lines as f64 - text.split('\n').count() as f64).abs() <= chunks;
    }

    // The counter can be UTF-16 code units, Go runes, or UTF-8 bytes. Slice at a character boundary in the same unit.
    let matches = |length_of: fn(char) -> usize| {
        let length = |text: &str| text.chars().map(length_of).sum::<usize>() as f64;
        let counts = chars - chunks..=chars + chunks;
        let mut count = 0.0;
        let ends = text.char_indices().map(|(at, char)| {
            count += length_of(char) as f64;
            (at + char.len_utf8(), count)
        });
        chars + length(&raw) + chunks >= length(text)
            && iter::once((0, 0.0))
                .chain(ends)
                .any(|(at, count)| counts.contains(&count) && collapse(&text[at..]) == tail)
    };
    matches(char::len_utf16) || matches(|_| 1) || matches(char::len_utf8)
}
