//! The questions and approvals that an agent holds for the phone, with the checks of their values (`src/claude-questions.mjs`). The store of the open
//! ones is `asb_engine::questions`. The texts keep a lone surrogate: the answer of a phone must have the same label (C-13).

use std::collections::HashSet;

use indexmap::IndexMap;

use crate::agy::request::{self, AnswerItem, Decision};
use crate::js::{Lossless, Units};

/// The longest held wait of a client.
pub const MAX_WAIT_MS: i64 = 25_000;
/// The Codex app shows its own approval after this time.
pub const CODEX_FIRST_MS: i64 = 115_000;
pub const PROVIDERS: [&str; 5] = ["claude", "codex", "opencode", "antigravity", "mcode"];
/// The 409 text of an answer to a request that a newer request of its session and kind replaced.
pub const REPLACED_ERROR: &str = "Replaced by a newer request.";

const PLAN: &str = "Plan";

/// `HIDDEN` of `scripts/asb-agent.mjs` and `bridge/src/approval.ts`: the controls but a tab and a newline, and the invisible and direction marks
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

#[derive(Clone, Debug, PartialEq)]
pub struct PhoneOption {
    pub label: Units,
    pub description: Option<Units>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhoneQuestion {
    pub question: Units,
    pub header: Option<Units>,
    pub options: Vec<PhoneOption>,
    pub multi_select: bool,
    /// `false`: the question takes no text of the user.
    pub allow_other: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalKind {
    Tool,
    Plan,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhoneDisplay {
    pub label: Units,
    pub text: Units,
    pub mono: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhoneApproval {
    pub kind: ApprovalKind,
    pub title: Units,
    pub display: Vec<PhoneDisplay>,
    /// A deny can have a note.
    pub note: bool,
    /// The app's own allow button when it is not "Allow once" (mcode only).
    pub allow_label: Option<Units>,
    /// A second, always-allow choice for a supporting agent (OpenCode, or an agy shell command).
    pub allow_always_label: Option<Units>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhoneDecision {
    pub decision: Decision,
    pub note: Option<Units>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhoneAnswers {
    /// The legacy text-to-answer map for Claude. It joins labels and Other with `, `. Two equal questions have one entry, with the last answer.
    answers: IndexMap<Units, Units>,
    /// The checked items in question order.
    pub items: Vec<AnswerItem>,
}

/// A JSON object without the entries that are `undefined`.
fn object<const N: usize>(entries: [(&str, Option<Lossless>); N]) -> Lossless {
    Lossless::Object(entries.into_iter().filter_map(|(key, value)| Some((key.into(), value?))).collect())
}

fn text(units: &Units) -> Option<Lossless> {
    Some(Lossless::String(units.clone()))
}

impl PhoneQuestion {
    pub fn to_json(&self) -> Lossless {
        let option = |option: &PhoneOption| {
            object([("label", text(&option.label)), ("description", option.description.as_ref().and_then(text))])
        };
        object([
            ("question", text(&self.question)),
            ("header", self.header.as_ref().and_then(text)),
            ("options", Some(Lossless::Array(self.options.iter().map(option).collect()))),
            ("multiSelect", Some(Lossless::Bool(self.multi_select))),
            ("allowOther", self.allow_other.map(Lossless::Bool)),
        ])
    }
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

impl PhoneApproval {
    pub fn to_json(&self) -> Lossless {
        let item = |item: &PhoneDisplay| {
            object([
                ("label", text(&item.label)),
                ("text", text(&item.text)),
                ("mono", Some(Lossless::Bool(item.mono))),
            ])
        };
        let kind = match self.kind {
            ApprovalKind::Tool => "tool",
            ApprovalKind::Plan => "plan",
        };
        object([
            ("kind", text(&kind.into())),
            ("title", text(&self.title)),
            ("display", Some(Lossless::Array(self.display.iter().map(item).collect()))),
            ("note", Some(Lossless::Bool(self.note))),
            ("allowLabel", self.allow_label.as_ref().and_then(text)),
            ("allowAlwaysLabel", self.allow_always_label.as_ref().and_then(text)),
        ])
    }
}

/// For the keys that ASB types into the app.
impl From<&PhoneApproval> for request::Approval {
    fn from(approval: &PhoneApproval) -> Self {
        let item =
            |item: &PhoneDisplay| request::DisplayItem { label: item.label.to_string_lossy(), text: item.text.clone() };
        Self { title: approval.title.to_string_lossy(), display: approval.display.iter().map(item).collect() }
    }
}

impl PhoneDecision {
    pub fn to_json(&self) -> Lossless {
        let decision = match self.decision {
            Decision::Allow => "allow",
            Decision::AllowAlways => "allow_always",
            Decision::Deny => "deny",
        };
        object([("decision", text(&decision.into())), ("note", self.note.as_ref().and_then(text))])
    }
}

impl PhoneAnswers {
    pub fn to_json(&self) -> Lossless {
        let answers = self.answers.iter().map(|(question, answer)| (question.clone(), Lossless::from(answer.clone())));
        let item = |item: &AnswerItem| {
            let selected = item.selected.iter().cloned().map(Lossless::from).collect();
            object([("selected", Some(Lossless::Array(selected))), ("other", item.other.as_ref().and_then(text))])
        };
        object([
            ("answers", Some(Lossless::Object(answers.collect()))),
            ("answerItems", Some(Lossless::Array(self.items.iter().map(item).collect()))),
        ])
    }
}

/// A question or a description can hold a code line: a tab and a newline are allowed there.
#[derive(Clone, Copy, PartialEq)]
enum Lines {
    One,
    Many,
}

/// The text of a value whose size in UTF-16 units is in the limits, without the control characters U+0000 to U+001F and U+007F.
fn checked_text(value: Option<&Lossless>, min: usize, max: usize, lines: Lines) -> Option<Units> {
    let Some(Lossless::String(units)) = value else { return None };
    let is_control = |unit: &u16| match unit {
        0x09 | 0x0a => lines == Lines::One,
        _ => *unit < 0x20 || *unit == 0x7f,
    };
    let is_good = (min..=max).contains(&units.len()) && !units.as_slice().iter().any(is_control);
    is_good.then(|| units.clone())
}

/// `None` for a value that is there and not good; `Some(None)` for a value that is not there.
fn optional<T>(value: Option<&Lossless>, check: impl FnOnce(&Lossless) -> Option<T>) -> Option<Option<T>> {
    value.map_or(Some(None), |value| check(value).map(Some))
}

fn flag(value: &Lossless) -> Option<bool> {
    if let Lossless::Bool(value) = value { Some(*value) } else { None }
}

fn items(value: &Lossless) -> Option<&[Lossless]> {
    if let Lossless::Array(items) = value { Some(items) } else { None }
}

/// The value is an object with each of these keys, some of the `optional` ones, and no other.
fn has_keys(value: &Lossless, needed: &[&str], optional: &[&str]) -> bool {
    let Lossless::Object(entries) = value else { return false };
    let count = needed.iter().filter(|key| value.get(key).is_some()).count();
    let known = count + optional.iter().filter(|key| value.get(key).is_some()).count();
    count == needed.len() && known == entries.len()
}

/// A copy with only the known keys, or `None` when a value is outside the limits.
pub fn checked_questions(questions: &Lossless) -> Option<Vec<PhoneQuestion>> {
    let questions = items(questions).filter(|questions| (1..=4).contains(&questions.len()))?;
    questions.iter().map(checked_question).collect()
}

fn checked_question(item: &Lossless) -> Option<PhoneQuestion> {
    let list = items(item.get("options")?).filter(|options| (1..=8).contains(&options.len()))?;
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
        multi_select: optional(item.get("multiSelect"), flag)?.unwrap_or(false),
        allow_other: optional(item.get("allowOther"), flag)?,
    })
}

/// A copy of an approval (`{ kind, title, display, note, allowLabel?, allowAlwaysLabel? }`, exact keys), or `None` outside the limits.
pub fn checked_approval(approval: &Lossless) -> Option<PhoneApproval> {
    if !has_keys(approval, &["display", "kind", "note", "title"], &["allowLabel", "allowAlwaysLabel"]) {
        return None;
    }
    let button = |value: &Lossless| checked_text(Some(value), 1, 64, Lines::One).filter(|label| label.trim() == *label);
    let kind = match approval.get("kind")? {
        Lossless::String(kind) if *kind == Units::from("tool") => ApprovalKind::Tool,
        Lossless::String(kind) if *kind == Units::from("plan") => ApprovalKind::Plan,
        _ => return None,
    };
    let list = items(approval.get("display")?).filter(|display| display.len() <= 8)?;
    let plan = Units::from(PLAN);
    let mut display: Vec<PhoneDisplay> = Vec::with_capacity(list.len());
    for item in list {
        if !has_keys(item, &["label", "mono", "text"], &[]) {
            return None;
        }
        let label = checked_text(item.get("label"), 1, 40, Lines::One)?;
        // A plan record has one long `Plan` text.
        let is_long = kind == ApprovalKind::Plan && label == plan && !display.iter().any(|other| other.label == plan);
        let text = checked_text(item.get("text"), 0, if is_long { 16_000 } else { 4_000 }, Lines::Many)?;
        display.push(PhoneDisplay { label, text, mono: flag(item.get("mono")?)? });
    }
    let max = if kind == ApprovalKind::Plan { 16_500 } else { 8_000 };
    if display.iter().map(|item| item.text.len()).sum::<usize>() > max {
        return None;
    }
    Some(PhoneApproval {
        kind,
        title: checked_text(approval.get("title"), 1, 300, Lines::One)?,
        display,
        note: flag(approval.get("note")?)?,
        allow_label: optional(approval.get("allowLabel"), button)?,
        allow_always_label: optional(approval.get("allowAlwaysLabel"), button)?,
    })
}

/// A phone decision on an approval (`{ decision, note? }`, exact keys). A note goes only with a deny of an approval that takes one.
pub fn checked_decision(approval: &PhoneApproval, value: &Lossless) -> Option<PhoneDecision> {
    if !has_keys(value, &["decision"], &["note"]) {
        return None;
    }
    let Some(Lossless::String(name)) = value.get("decision") else { return None };
    let decision = match name.to_string_lossy().as_str() {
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
pub fn answers_for(questions: &[PhoneQuestion], answers: &Lossless) -> Option<PhoneAnswers> {
    let list = items(answers).filter(|items| items.len() == questions.len())?;
    let mut result = PhoneAnswers { answers: IndexMap::new(), items: Vec::with_capacity(list.len()) };
    for (question, item) in questions.iter().zip(list) {
        let item = answer_for(question, item)?;
        let parts: Vec<&[u16]> = item.selected.iter().chain(&item.other).map(Units::as_slice).collect();
        result.answers.insert(question.question.clone(), parts.join(Units::from(", ").as_slice()).into());
        result.items.push(item);
    }
    Some(result)
}

fn answer_for(question: &PhoneQuestion, item: &Lossless) -> Option<AnswerItem> {
    if !has_keys(item, &["selected"], &["other"]) {
        return None;
    }
    let mut selected = Vec::new();
    for label in items(item.get("selected")?)? {
        let Lossless::String(label) = label else { return None };
        if !question.options.iter().any(|option| option.label == *label) {
            return None;
        }
        selected.push(label.clone());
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
