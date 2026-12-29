//! The questions, answers, and approvals that ASB types into agy and mcode. The texts of the app keep each lone surrogate: a terminal shows
//! U+FFFD in its place, so such a text matches no screen, and ASB types nothing.

use crate::js::{self, Units};

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub question: Units,
    /// The labels.
    pub options: Vec<Units>,
    pub multi_select: bool,
}

impl Question {
    /// The number of an option from 1, or 0 for a label that is not there.
    pub(crate) fn number_of(&self, label: &Units) -> usize {
        self.options.iter().position(|option| option == label).map_or(0, |index| index + 1)
    }
}

/// The answer to one question.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnswerItem {
    pub selected: Vec<Units>,
    pub other: Option<Units>,
}

/// A labeled text of an approval card.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayItem {
    pub label: String,
    pub text: Units,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Approval {
    pub title: String,
    pub display: Vec<DisplayItem>,
}

impl Approval {
    /// The first item with one of these labels.
    pub(crate) fn item(&self, labels: &[&str]) -> Option<&DisplayItem> {
        self.display.iter().find(|item| labels.contains(&item.label.as_str()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    AllowAlways,
    Deny,
}

/// What became of the keys for an answer or a decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOutcome {
    /// `true`: the prompt left after the keys.
    Done,
    /// `false`
    Failed,
    /// `null`: the app does not ask this now.
    Closed,
    /// `'no-form'` (agy): the screen shows no answer form.
    NoForm,
    /// `MCODE_UNKNOWN` (mcode): a key went out, but the prompt did not change, so the request is not tried again.
    Unknown,
}

/// The text for a compare with a terminal screen. A lone surrogate is U+FFFF, which no app writes in its place: the same size, and never equal
/// to the U+FFFD of the screen.
pub(crate) fn screen_text(text: &Units) -> String {
    char::decode_utf16(text.as_slice().iter().copied()).map(|char| char.unwrap_or('\u{ffff}')).collect()
}

/// The text with no white space.
pub(crate) fn compact(text: &str) -> String {
    text.chars().filter(|char| !js::is_white_space(*char)).collect()
}

/// `compact` for a cut in the middle of an emoji.
pub(crate) fn compact_units(text: &Units) -> Vec<u16> {
    text.as_slice()
        .iter()
        .copied()
        .filter(|unit| !char::from_u32(u32::from(*unit)).is_some_and(js::is_white_space))
        .collect()
}

/// `text.indexOf(part)`
pub(crate) fn position_of(text: &[u16], part: &[u16]) -> Option<usize> {
    if part.is_empty() { Some(0) } else { text.windows(part.len()).position(|units| units == part) }
}

/// `compact(text).includes(compact(part))`. The part can end with the half of an emoji that the text has complete.
pub(crate) fn compact_includes(text: &str, part: &Units) -> bool {
    position_of(&compact_units(&Units::from(text)), &compact_units(part)).is_some()
}

pub(crate) fn trim_end(text: &str) -> &str {
    text.trim_end_matches(js::is_white_space)
}

pub(crate) fn trim_start(text: &str) -> &str {
    text.trim_start_matches(js::is_white_space)
}
