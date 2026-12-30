//! The questions and approvals that an agent holds for the phone, with the checks of their values. The store of the open
//! ones is `asb_engine::questions`.

use std::collections::HashSet;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::agy::request::{self, AnswerItem, Decision};
use crate::js;
use crate::local_http::exact_keys;

/// The longest held wait of a client.
pub const MAX_WAIT_MS: i64 = 25_000;
/// The Codex app shows its own approval after this time.
pub const CODEX_FIRST_MS: i64 = 28_000;
pub const PROVIDERS: [&str; 5] = ["claude", "codex", "opencode", "antigravity", "mcode"];
/// The 409 text of an answer to a request that a newer request of its session and kind replaced.
pub const REPLACED_ERROR: &str = "Replaced by a newer request.";

/// The largest text of one display item, in UTF-16 units. The phone app has the same two limits.
pub const MAX_DISPLAY_TEXT: usize = 16_000;
pub const MAX_DISPLAY: usize = 32_000;

/// The controls but a tab and a newline, and the invisible and direction marks
/// that can make a command look like another one.
pub fn is_hidden(char: char) -> bool {
    matches!(char, '\0'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    Question,
    Approval,
}

impl RequestKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Approval => "approval",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PhoneOption {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneQuestion {
    pub question: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub options: Vec<PhoneOption>,
    pub multi_select: bool,
    /// `false`: the question takes no text of the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_other: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalKind {
    Tool,
    Plan,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PhoneDisplay {
    pub label: String,
    pub text: String,
    pub mono: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneApproval {
    pub kind: ApprovalKind,
    pub title: String,
    pub display: Vec<PhoneDisplay>,
    /// A deny can have a note.
    pub note: bool,
    /// The app's own allow button when it is not "Allow once" (mcode only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_label: Option<String>,
    /// A second, always-allow choice for a supporting agent (OpenCode, or an agy shell command).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_always_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PhoneDecision {
    pub decision: Decision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PhoneAnswers {
    /// The legacy text-to-answer map for Claude. It joins labels and Other with `, `. Two equal questions have one entry, with the last answer.
    answers: Map<String, Value>,
    /// The checked items in question order.
    #[serde(rename = "answerItems")]
    pub items: Vec<AnswerItem>,
}

/// For the keys that ASB types into the app.
impl From<&PhoneQuestion> for request::Question {
    fn from(question: &PhoneQuestion) -> Self {
        Self {
            question: question.question.clone(),
            options: question.options.iter().map(|option| option.label.clone()).collect(),
            multi_select: question.multi_select,
        }
    }
}

/// For the keys that ASB types into the app.
impl From<&PhoneApproval> for request::Approval {
    fn from(approval: &PhoneApproval) -> Self {
        let item = |item: &PhoneDisplay| request::DisplayItem { label: item.label.clone(), text: item.text.clone() };
        Self { title: approval.title.clone(), display: approval.display.iter().map(item).collect() }
    }
}

/// A question or a description can hold a code line: a tab and a newline are allowed there.
#[derive(Clone, Copy, PartialEq)]
enum Lines {
    One,
    Many,
}

/// The text of a value whose size in UTF-16 units is in the limits, without the control characters U+0000 to U+001F and U+007F.
fn checked_text(value: Option<&Value>, min: usize, max: usize, lines: Lines) -> Option<String> {
    let text = value?.as_str()?;
    let is_control = |char: char| match char {
        '\t' | '\n' => lines == Lines::One,
        _ => char.is_ascii_control(),
    };
    ((min..=max).contains(&js::utf16_len(text)) && !text.contains(is_control)).then(|| text.to_owned())
}

/// `None` for a value that is there and not good; `Some(None)` for a value that is not there.
fn optional<T>(value: Option<&Value>, check: impl FnOnce(&Value) -> Option<T>) -> Option<Option<T>> {
    value.map_or(Some(None), |value| check(value).map(Some))
}

/// A copy with only the known keys, or `None` when a value is outside the limits.
pub fn checked_questions(questions: &Value) -> Option<Vec<PhoneQuestion>> {
    let questions = questions.as_array().filter(|questions| (1..=4).contains(&questions.len()))?;
    questions.iter().map(checked_question).collect()
}

fn checked_question(item: &Value) -> Option<PhoneQuestion> {
    let list = item.get("options")?.as_array().filter(|options| (1..=8).contains(&options.len()))?;
    let mut options: Vec<PhoneOption> = Vec::with_capacity(list.len());
    for option in list {
        let label = checked_text(option.get("label"), 1, 200, Lines::One)?;
        if options.iter().any(|other| other.label == label) {
            return None;
        }
        let description = option.get("description");
        let description = optional(description, |value| checked_text(Some(value), 0, 1_000, Lines::Many))?;
        options.push(PhoneOption { label, description });
    }
    Some(PhoneQuestion {
        question: checked_text(item.get("question"), 1, 2_000, Lines::Many)?,
        header: optional(item.get("header"), |value| checked_text(Some(value), 0, 100, Lines::One))?,
        options,
        multi_select: optional(item.get("multiSelect"), Value::as_bool)?.unwrap_or(false),
        allow_other: optional(item.get("allowOther"), Value::as_bool)?,
    })
}

/// A copy of an approval (`{ kind, title, display, note, allowLabel?, allowAlwaysLabel? }`, exact keys), or `None` outside the limits.
pub fn checked_approval(approval: &Value) -> Option<PhoneApproval> {
    if !exact_keys(approval, &["display", "kind", "note", "title"], &["allowLabel", "allowAlwaysLabel"]) {
        return None;
    }
    let button = |value: &Value| checked_text(Some(value), 1, 64, Lines::One).filter(|label| js::trim(label) == label);
    let kind = match approval.get("kind")?.as_str()? {
        "tool" => ApprovalKind::Tool,
        "plan" => ApprovalKind::Plan,
        _ => return None,
    };
    let list = approval.get("display")?.as_array().filter(|display| display.len() <= 8)?;
    let mut display: Vec<PhoneDisplay> = Vec::with_capacity(list.len());
    for item in list {
        if !exact_keys(item, &["label", "mono", "text"], &[]) {
            return None;
        }
        let label = checked_text(item.get("label"), 1, 40, Lines::One)?;
        let text = checked_text(item.get("text"), 0, MAX_DISPLAY_TEXT, Lines::Many)?;
        display.push(PhoneDisplay { label, text, mono: item.get("mono")?.as_bool()? });
    }
    if display.iter().map(|item| js::utf16_len(&item.text)).sum::<usize>() > MAX_DISPLAY {
        return None;
    }
    Some(PhoneApproval {
        kind,
        title: checked_text(approval.get("title"), 1, 300, Lines::One)?,
        display,
        note: approval.get("note")?.as_bool()?,
        allow_label: optional(approval.get("allowLabel"), button)?,
        allow_always_label: optional(approval.get("allowAlwaysLabel"), button)?,
    })
}

/// A phone decision on an approval (`{ decision, note? }`, exact keys). A note goes only with a deny of an approval that takes one.
pub fn checked_decision(approval: &PhoneApproval, value: &Value) -> Option<PhoneDecision> {
    if !exact_keys(value, &["decision"], &["note"]) {
        return None;
    }
    let decision = match value.get("decision")?.as_str()? {
        // The baseline drops a note here, and does not refuse it.
        "allow_always" => {
            return approval
                .allow_always_label
                .is_some()
                .then_some(PhoneDecision { decision: Decision::AllowAlways, note: None });
        }
        "allow" => Decision::Allow,
        "deny" => Decision::Deny,
        _ => return None,
    };
    let note = optional(value.get("note"), |note| {
        let is_allowed = decision == Decision::Deny && approval.note;
        checked_text(Some(note), 1, 500, Lines::Many).filter(|_| is_allowed)
    })?;
    Some(PhoneDecision { decision, note })
}

/// The answers of a phone (`[{ selected, other? }]`), one for each question.
pub fn answers_for(questions: &[PhoneQuestion], answers: &Value) -> Option<PhoneAnswers> {
    let list = answers.as_array().filter(|items| items.len() == questions.len())?;
    let mut result = PhoneAnswers { answers: Map::new(), items: Vec::with_capacity(list.len()) };
    for (question, item) in questions.iter().zip(list) {
        let item = answer_for(question, item)?;
        let parts: Vec<&str> = item.selected.iter().chain(&item.other).map(String::as_str).collect();
        result.answers.insert(question.question.clone(), parts.join(", ").into());
        result.items.push(item);
    }
    Some(result)
}

fn answer_for(question: &PhoneQuestion, item: &Value) -> Option<AnswerItem> {
    if !exact_keys(item, &["selected"], &["other"]) {
        return None;
    }
    let mut selected = Vec::new();
    for label in item.get("selected")?.as_array()? {
        let label = label.as_str()?;
        if !question.options.iter().any(|option| option.label == label) {
            return None;
        }
        selected.push(label.to_owned());
    }
    if selected.iter().collect::<HashSet<_>>().len() != selected.len() {
        return None;
    }
    let other = optional(item.get("other"), |other| {
        checked_text(Some(other), 1, 2_000, Lines::Many).filter(|_| question.allow_other != Some(false))
    })?;
    let count = selected.len() + usize::from(other.is_some());
    let is_good = if question.multi_select { count > 0 } else { count == 1 };
    is_good.then_some(AnswerItem { selected, other })
}
