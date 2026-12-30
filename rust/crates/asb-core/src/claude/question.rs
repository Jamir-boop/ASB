//! The question texts for the phone, in memory only and only while the phone text switch is on.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use indexmap::{IndexMap, IndexSet};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::lifecycle::MAX_ENTRIES;
use super::lock;
use crate::data_cache::remember_bounded;
use crate::js::{self, Lossless, Units};
use crate::thread::Thread;

/// The Claude Desktop card "Start this in its own session?": with `initiation: 'offer'` the tool result comes only after the user clicks a
/// button, so the chat waits like a question. Other initiations return at once.
pub(super) const OFFER_TOOL: &str = "mcp__ccd_session__start_session";
const OFFER_QUESTION: &str = "Start this in its own session?";
pub(super) const QUESTION_TOOL: &str = "AskUserQuestion";
/// The start of the pending ID of a wrap-up ask. No tool result has such an ID, so none deletes it.
pub(super) const WRAP_UP_ID: &str = "wrap-up:";
const MAX_QUESTION_CHARS: usize = 300;
pub const WRAP_UP_ASK_CHARS: usize = 2000;
const WRAP_UP_LABELS: usize = 8;

/// A pending tool that asks the user a question: AskUserQuestion (also a wrap-up ask) or the offer card. Only AskUserQuestion takes an
/// answer from the phone; the offer is answered on the PC.
pub fn is_claude_question_tool(tool: &str) -> bool {
    tool == QUESTION_TOOL || tool == OFFER_TOOL
}

/// The ask of a wrap-up, its reply labels, and the labels of its app actions. Only the ask keeps a lone surrogate: the baseline makes a flat
/// copy of each label through UTF-8 (`flatId`), so a label has U+FFFD there, and two labels can become one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WrapUpText {
    ask: Units,
    replies: Vec<String>,
    app_actions: Vec<String>,
}

/// The phone text switch and the wrap-up texts of its current value.
#[derive(Default)]
pub(super) struct QuestionText {
    is_kept: AtomicBool,
    /// A read that started before a switch change is not kept, so no cached entry has text from the other switch value.
    generation: AtomicU64,
    /// By tool use ID.
    wrap_ups: Mutex<IndexMap<String, WrapUpText>>,
}

impl QuestionText {
    pub fn is_kept(&self) -> bool {
        self.is_kept.load(Ordering::SeqCst)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Gives true when the value changed. The wrap-up texts belong to one value: a change drops them, and a read after it makes them again.
    pub fn set(&self, is_on: bool) -> bool {
        let mut wrap_ups = lock(&self.wrap_ups);
        if self.is_kept.swap(is_on, Ordering::SeqCst) == is_on {
            return false;
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        wrap_ups.clear();
        true
    }

    /// Keeps the text of the wrap-up call at `index` of the content of the record in `line`; a call with no ask has none.
    pub fn note_wrap_up(&self, id: &str, line: &str, index: usize) {
        if !self.is_kept() {
            return;
        }
        let text = js::parse_lossless(line).ok().and_then(|event| wrap_up_text(&event, index));
        let mut wrap_ups = lock(&self.wrap_ups);
        // The switch can change during the parse.
        if !self.is_kept() {
            return;
        }
        match text {
            Some(text) => remember_bounded(&mut wrap_ups, id.to_owned(), text, MAX_ENTRIES),
            None => drop(wrap_ups.shift_remove(id)),
        }
    }

    pub fn drop_wrap_up(&self, id: &str) {
        lock(&self.wrap_ups).shift_remove(id);
    }

    /// The question of a new pending tool, or `None` while the switch is off.
    pub fn of_tool(&self, tool: &Value) -> Option<String> {
        if !self.is_kept() {
            return None;
        }
        pending_question_text(tool)
    }

    pub fn next_step(&self, thread: &Thread) -> Option<NextStep> {
        let id = thread
            .pending_tools
            .iter()
            .filter(|tool| tool.tool == QUESTION_TOOL)
            .find_map(|tool| tool.id.strip_prefix(WRAP_UP_ID))?;
        let text = lock(&self.wrap_ups).get(id).cloned()?;
        let digest = Sha256::digest(format!("next-step\0{}\0{id}", thread.cli_session_id));
        let request_id = digest[..16].iter().map(|byte| format!("{byte:02x}")).collect();
        Some(NextStep { request_id, ask: text.ask, replies: text.replies, app_actions: text.app_actions })
    }
}

/// The open next-step question of a Claude Desktop Code session (`nextStepQuestion`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NextStep {
    pub request_id: String,
    pub ask: Units,
    /// The labels of the replies that the phone offers. The user can also write another text.
    pub replies: Vec<String>,
    /// The labels of the buttons that only the app can do.
    pub app_actions: Vec<String>,
}

impl NextStep {
    /// The question record of the phone routes.
    pub fn to_json(&self) -> Lossless {
        let text = |text: &str| Lossless::String(text.into());
        let ask = || Lossless::from(self.ask.clone());
        let option = |label: &String| object([("label", text(label)), ("description", text(""))]);
        let question = object([
            ("question", ask()),
            ("header", text("")),
            ("options", Lossless::Array(self.replies.iter().map(option).collect())),
            ("multiSelect", Lossless::Bool(false)),
            ("allowOther", Lossless::Bool(true)),
        ]);
        object([
            ("requestId", text(&self.request_id)),
            ("kind", text("next-step")),
            ("appActions", Lossless::Array(self.app_actions.iter().map(|label| text(label)).collect())),
            ("ask", ask()),
            ("questions", Lossless::Array(vec![question])),
        ])
    }
}

fn object<const N: usize>(entries: [(&str, Lossless); N]) -> Lossless {
    Lossless::Object(entries.into_iter().map(|(key, value)| (key.into(), value)).collect())
}

/// The first question (an offer: its card text and title), trimmed, at most 300 characters (cut at a word, with `...`). Nothing else from
/// the tool input is kept.
fn pending_question_text(tool: &Value) -> Option<String> {
    let input = tool.get("input");
    let text = match tool.get("name")?.as_str()? {
        OFFER_TOOL => {
            let title = input.and_then(|input| input.get("title")).and_then(Value::as_str).unwrap_or("");
            format!("{OFFER_QUESTION} {title}")
        }
        QUESTION_TOOL => {
            let question = match input?.get("questions") {
                Some(Value::Array(questions)) => questions.first()?.get("question"),
                _ => input?.get("question"),
            };
            question?.as_str()?.to_owned()
        }
        _ => return None,
    };
    let text = js::trim(&text);
    if text.is_empty() {
        return None;
    }
    if text.chars().count() <= MAX_QUESTION_CHARS {
        return Some(text.to_owned());
    }
    let cut_at = |count: usize| text.char_indices().nth(count).map_or(text.len(), |(at, _)| at);
    let cut = &text[..cut_at(MAX_QUESTION_CHARS - 3)];
    // The last whole word: drop a cut word, unless the cut is at a word end.
    let is_word_end = text[cut.len()..].starts_with(js::is_white_space);
    let space = cut.rfind(js::is_white_space).filter(|space| *space > 0 && !is_word_end);
    Some(format!("{}...", cut[..space.unwrap_or(cut.len())].trim_end_matches(js::is_white_space)))
}

/// The ask cut to 2000 code points, the reply labels of `actions` items with no `action`, and the app action labels of items with one.
/// Nothing else of the input is kept.
fn wrap_up_text(event: &Lossless, index: usize) -> Option<WrapUpText> {
    let input = items(event.get("message")?.get("content")).get(index)?.get("input")?;
    let ask = trimmed_text(input.get("ask"))?;
    let length = ask.to_string_lossy().chars().take(WRAP_UP_ASK_CHARS).map(char::len_utf16).sum::<usize>();
    let ask = ask.slice(0, Some(length as isize));
    if ask.is_empty() {
        return None;
    }
    let actions = items(input.get("actions"));
    Some(WrapUpText { ask, replies: labels(actions, false), app_actions: labels(actions, true) })
}

fn items(value: Option<&Lossless>) -> &[Lossless] {
    if let Some(Lossless::Array(items)) = value { items } else { &[] }
}

fn trimmed_text(value: Option<&Lossless>) -> Option<Units> {
    if let Some(Lossless::String(text)) = value { Some(text.trim()) } else { None }
}

/// The same limits as for a question: labels of 1 to 200 code points after the trim, each one once, at most 8.
fn labels(actions: &[Lossless], with_action: bool) -> Vec<String> {
    let labels: IndexSet<String> = actions
        .iter()
        .filter(|item| item.get("action").is_some() == with_action)
        .filter_map(|item| Some(trimmed_text(item.get("label"))?.to_string_lossy()))
        .filter(|label| (1..=200).contains(&label.chars().count()))
        .collect();
    labels.into_iter().take(WRAP_UP_LABELS).collect()
}
