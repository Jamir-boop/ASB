//! The question and approval cards of the chat pane without widgets.

use serde_json::{Map, Value};

use super::chat_rules::{
    ANSWER_NOT_TAKEN, ANSWERED_ON_PC, AnswerOutcome, NEXT_STEP_OTHER_LIMIT, OTHER_LIMIT, QUESTION_CLOSED,
    REPLACED_REQUEST, SEND_NOT_READY, clean_other, question_answers,
};
use super::py;
use super::row::{Row, RowRead};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    Approval,
    Question,
}

impl RequestKind {
    /// Android shows the open approval, then the open question.
    pub const ALL: [Self; 2] = [Self::Approval, Self::Question];

    /// The key of the request in a session of the dashboard
    pub fn name(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Question => "question",
        }
    }
}

fn is_question_item(item: &Value) -> bool {
    let has_labels = |options: &Value| {
        options.as_array().is_some_and(|options| {
            options.iter().all(|option| option.is_object() && option.get("label").is_some_and(Value::is_string))
        })
    };
    item.get("question").is_some_and(Value::is_string) && item.get("options").is_none_or(has_labels)
}

/// A request field of a dashboard row that the card can show
fn is_valid_request(kind: RequestKind, value: &Row) -> bool {
    let is_text = |key: &str| value.get(key).is_some_and(Value::is_string);
    is_text("requestId")
        && match kind {
            RequestKind::Approval => is_text("title"),
            RequestKind::Question => items_of(value, "questions")
                .is_some_and(|items| (1..=4).contains(&items.len()) && items.iter().all(is_question_item)),
        }
}

fn items_of<'a>(value: &'a Row, key: &str) -> Option<&'a Vec<Value>> {
    value.get(key).and_then(Value::as_array)
}

/// The open requests of a session that the pane can show, each with its key
pub fn open_requests(row: &Row) -> Vec<(String, RequestKind, Row)> {
    let request = |kind: RequestKind| {
        let value = row.get(kind.name())?.as_object().filter(|value| is_valid_request(kind, value))?;
        Some((format!("{}:{}", kind.name(), value.text("requestId")), kind, value.clone()))
    };
    RequestKind::ALL.into_iter().filter_map(request).collect()
}

/// The state of a card. It takes input only while it is ready.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CardStatus {
    #[default]
    Ready,
    Sending,
    Sent,
    Closed,
    Replaced,
    Off,
    Refused,
    /// The words of the PC
    Text(String),
}

impl CardStatus {
    /// The state of a question card after an answer
    pub fn of_question(outcome: AnswerOutcome) -> Self {
        match outcome {
            AnswerOutcome::Sent => Self::Sent,
            AnswerOutcome::Closed => Self::Closed,
            AnswerOutcome::Replaced => Self::Replaced,
            AnswerOutcome::Off => Self::Off,
            AnswerOutcome::Refused => Self::Refused,
            AnswerOutcome::Text(text) | AnswerOutcome::Error(text) => Self::Text(text),
        }
    }

    /// An approval does not show the PC's refusal words: only a failure shows its text.
    pub fn of_approval(outcome: AnswerOutcome) -> Self {
        match outcome {
            AnswerOutcome::Text(_) => Self::Refused,
            other => Self::of_question(other),
        }
    }

    /// The line below the choices or above the buttons
    pub fn line(&self, kind: RequestKind) -> &str {
        let (closed, off) = match kind {
            RequestKind::Approval => (ANSWERED_ON_PC, "Approvals are off on the PC."),
            RequestKind::Question => (QUESTION_CLOSED, "Answers are off on the PC."),
        };
        match self {
            Self::Ready => "",
            Self::Sending => "Sending",
            Self::Sent => "Sent",
            Self::Closed => closed,
            Self::Replaced => REPLACED_REQUEST,
            Self::Off => off,
            Self::Refused => ANSWER_NOT_TAKEN,
            Self::Text(text) => text,
        }
    }

    /// The choices cannot change any more, or the answer is on its way.
    fn is_locked(&self) -> bool {
        matches!(self, Self::Sending | Self::Sent | Self::Closed | Self::Replaced)
    }
}

/// The questions of a request with the choices of the user. The choices live in the card only.
#[derive(Clone, Debug, Default)]
pub struct QuestionState {
    pub value: Row,
    pub selected: Vec<Vec<String>>,
    /// The Other text of each question
    pub other: Vec<String>,
    pub status: CardStatus,
}

/// A choice of a question
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice<'a> {
    pub label: &'a str,
    pub description: &'a str,
}

impl QuestionState {
    pub fn new(value: Row) -> Self {
        let count = items_of(&value, "questions").map_or(0, Vec::len);
        Self { value, selected: vec![Vec::new(); count], other: vec![String::new(); count], ..Self::default() }
    }

    pub fn is_next_step(&self) -> bool {
        self.value.text("kind") == "next-step"
    }

    /// The PC cannot take this question now.
    pub fn is_blocked(&self) -> bool {
        self.value.get("live") == Some(&Value::Bool(false))
    }

    pub fn other_limit(&self) -> usize {
        if self.is_next_step() { NEXT_STEP_OTHER_LIMIT } else { OTHER_LIMIT }
    }

    pub fn items(&self) -> Vec<&Row> {
        items_of(&self.value, "questions").into_iter().flatten().filter_map(Value::as_object).collect()
    }

    fn is_multiple(&self, index: usize) -> bool {
        self.items().get(index).is_some_and(|item| item.truthy("multiSelect"))
    }

    pub fn choices(item: &Row) -> Vec<Choice<'_>> {
        let options = items_of(item, "options").into_iter().flatten().filter_map(Value::as_object);
        options.map(|option| Choice { label: option.text("label"), description: option.text("description") }).collect()
    }

    pub fn takes_other(item: &Row) -> bool {
        item.get("allowOther").is_none_or(py::truthy)
    }

    /// The steps that the agent can do itself on the PC
    pub fn app_actions(&self) -> Vec<String> {
        let actions = items_of(&self.value, "appActions").into_iter().flatten();
        if self.is_next_step() { actions.map(|action| py::str_of(action).into_owned()).collect() } else { Vec::new() }
    }

    pub fn is_selected(&self, index: usize, label: &str) -> bool {
        self.selected.get(index).is_some_and(|labels| labels.iter().any(|known| known == label))
    }

    /// The user turned a choice on or off. `false` for a choice that goes off because the user takes another one of its group: the widgets must
    /// not change then.
    pub fn toggled(&mut self, index: usize, label: &str, is_active: bool) -> bool {
        if self.status != CardStatus::Ready {
            return true;
        }
        if !self.is_multiple(index) {
            if is_active {
                self.selected[index] = vec![label.into()];
                self.other[index].clear();
            }
            return is_active;
        }
        // The options order, so the body does not depend on the click order.
        let now = &self.selected[index];
        let is_on = |choice: &Choice| now.iter().any(|known| known == choice.label) != (choice.label == label);
        let items = self.items();
        let labels = Self::choices(items[index]).into_iter().filter(is_on).map(|choice| choice.label.into()).collect();
        self.selected[index] = labels;
        true
    }

    /// The user changed an Other text.
    pub fn typed(&mut self, index: usize, text: &str) {
        if self.status != CardStatus::Ready {
            return;
        }
        self.other[index] = text.into();
        if !text.is_empty() && !self.is_multiple(index) {
            self.selected[index].clear();
        }
    }

    pub fn answers(&self) -> Option<Vec<Value>> {
        question_answers(&self.value, &self.selected, &self.other)
    }

    /// Why Send does not work
    pub fn send_description(&self) -> &'static str {
        if self.status.is_locked() || self.answers().is_some() { "" } else { SEND_NOT_READY }
    }

    /// The body that the phone sends, or `None` when the card cannot send
    pub fn body(&self) -> Option<Value> {
        let answers = self.answers().filter(|_| self.status == CardStatus::Ready)?;
        let mut body = Map::new();
        body.insert("requestId".into(), self.value.text("requestId").into());
        body.insert("answers".into(), answers.into());
        Some(body.into())
    }
}

/// A decision of an approval card
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Deny,
    Allow,
    AllowAlways,
}

/// The body that the phone sends. The note goes only with a deny.
pub fn decision_body(approval: &Row, decision: Decision, note: &str) -> Value {
    let word = match decision {
        Decision::Deny => "deny",
        Decision::Allow => "allow",
        Decision::AllowAlways => "allow_always",
    };
    let mut body = Map::new();
    body.insert("requestId".into(), approval.text("requestId").into());
    body.insert("decision".into(), word.into());
    let note = clean_other(note);
    if decision == Decision::Deny && !py::strip(&note).is_empty() {
        body.insert("note".into(), note.into());
    }
    body.into()
}

/// The label of the third button. Only a request whose agent can save a permission has it.
pub fn always_label(approval: &Row) -> Option<&str> {
    approval.get("allowAlwaysLabel").and_then(Value::as_str)
}

/// A detail of an approval
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Detail<'a> {
    pub label: &'a str,
    pub text: &'a str,
    pub is_mono: bool,
}

pub fn approval_details(approval: &Row) -> Vec<Detail<'_>> {
    let items = items_of(approval, "display").into_iter().flatten().filter_map(Value::as_object);
    items
        .map(|item| Detail { label: item.text("label"), text: item.text("text"), is_mono: item.truthy("mono") })
        .collect()
}
