//! The titles of a card, and the cut of a text at a width.

use super::combining;
use crate::logic::py;

// shortcut: a Comfortable column wider than about 370 px shows the … before its two lines are full; raise the limit if wide columns are common.
pub const CARD_TITLE_CHARS: usize = 85;

/// The title of a card on one line.
pub fn card_title(title: &str) -> String {
    // Pango lays out the whole label text, also when the card shows only two lines; some titles are long prompts.
    let text = py::split_whitespace_join(title);
    if text.is_empty() {
        "Untitled session".into()
    } else if py::char_len(&text) <= CARD_TITLE_CHARS {
        text
    } else {
        format!("{}…", py::first_chars(&text, CARD_TITLE_CHARS - 1).trim_end_matches(py::is_space))
    }
}

/// `unicodedata.combining(char) != 0`
fn is_combining(char: char) -> bool {
    // An odd number of changes comes before a combining character.
    combining::CHANGES.partition_point(|change| *change <= u32::from(char)) % 2 == 1
}

/// The byte places where a cut keeps the characters whole.
// shortcut: a cut never falls before a combining mark, a variation selector, or a joiner, but it can split other
// grapheme clusters (some flags); use the Pango cursor positions when the bindings can read their bit fields.
fn cut_places(text: &str) -> Vec<usize> {
    let mut before = None;
    let mut places = Vec::new();
    for (index, char) in text.char_indices() {
        let goes_on =
            is_combining(char) || matches!(char, '\u{200d}' | '\u{fe0e}' | '\u{fe0f}') || before == Some('\u{200d}');
        if index == 0 || !goes_on {
            places.push(index);
        }
        before = Some(char);
    }
    places
}

/// The text when it fits the width, else its longest start that fits with "…" after it, with no white space before the "…".
/// measure(text) gives a width in the unit of width.
pub fn ellipsis_cut(text: &str, width: f64, mut measure: impl FnMut(&str) -> f64) -> String {
    if measure(text) <= width {
        return text.into();
    }
    let places = cut_places(text);
    let (mut low, mut high) = (0, places.len().saturating_sub(1));
    while low < high {
        let middle = (low + high).div_ceil(2);
        if measure(&format!("{}…", &text[..places[middle]])) <= width {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    let end = places.get(low).copied().unwrap_or(0);
    format!("{}…", text[..end].trim_end_matches(py::is_space))
}
