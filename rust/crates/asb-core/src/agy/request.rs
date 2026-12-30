//! The questions, answers, and approvals that ASB types into agy and mcode.

use serde::Serialize;

use crate::js;

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub question: String,
    /// The labels.
    pub options: Vec<String>,
    pub multi_select: bool,
}

impl Question {
    /// The number of an option from 1, or 0 for a label that is not there.
    pub(crate) fn number_of(&self, label: &str) -> usize {
        self.options.iter().position(|option| option == label).map_or(0, |index| index + 1)
    }
}

/// The answer to one question.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AnswerItem {
    pub selected: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other: Option<String>,
}

/// A labeled text of an approval card.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayItem {
    pub label: String,
    pub text: String,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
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

/// The text with no white space.
pub(crate) fn compact(text: &str) -> String {
    text.chars().filter(|char| !js::is_white_space(*char)).collect()
}

/// `compact(text).includes(compact(part))`
pub(crate) fn compact_includes(text: &str, part: &str) -> bool {
    compact(text).contains(&compact(part))
}

pub(crate) fn trim_end(text: &str) -> &str {
    text.trim_end_matches(js::is_white_space)
}

pub(crate) fn trim_start(text: &str) -> &str {
    text.trim_start_matches(js::is_white_space)
}
