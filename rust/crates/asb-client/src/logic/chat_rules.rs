//! The rules and texts of the chat pane and its question and approval cards.

use serde_json::{Map, Value, json};

use super::activity_text::format_count;
use super::colors::{contrast, mix_color};
use super::py;
use super::row::{Row, RowRead};

// Keep these in sync with Android ChatScreen.kt, ChatTools.kt and Composer.kt.
pub const CHAT_NONE: &str = "This session has no chat to show.";
pub const CHAT_FAILED: &str = "Cannot load the chat. Retrying.";
pub const CHAT_REFRESH_FAILED: &str = "Showing the last loaded messages. Retrying.";
pub const CHAT_EMPTY: &str = "No messages yet.";
pub const CHAT_OLDER: &str = "Older turns are not shown.";
pub const CHAT_TURN_CUT: &str = "The rest of this reply is on the PC.";
pub const JUMP_TO_LATEST: &str = "Jump to latest";
pub const JUMP_TO_LATEST_NEW_REPLY: &str = "New reply · Jump to latest";
pub const SEND_ONLY_NOTE: &str =
    "Chat history is not read for Antigravity CLI sessions. Messages are typed into the session on the PC.";
pub const CHAT_POLL_MS: u32 = 5_000;
pub const CHAT_POLL_FAST_MS: u32 = 2_000;
pub const CHAT_HISTORY_LIMIT: usize = 300;
pub const MESSAGE_LIMIT: usize = 12_000;
pub const AGY_MESSAGE_LIMIT: usize = 4_000;
pub const DRAFT_LIMIT: usize = 20_000;
pub const DRAFT_CUT_NOTICE: &str = "Text was cut to 20,000 characters.";
pub const MESSAGE_SENT: &str = "Sent.";
pub const MESSAGE_SENT_WORKING: &str = "Sent. The session reads it while it works.";
pub const MESSAGE_SENT_AT_PROMPT: &str = "Sent. The session gets it when it is at its prompt.";
pub const MESSAGE_FAILED: &str = "Delivery not confirmed. Retry will not send a duplicate.";
pub const MESSAGE_REFUSED_NOT_LIVE: &str = "Not sent. Open the session on the PC, then tap Send again.";
pub const MESSAGE_SENDING: &str = "Sending";
pub const CHAT_APPS: [(&str, &str); 8] = [
    ("codex", "Codex"),
    ("opencode", "OpenCode"),
    ("antigravity", "Antigravity"),
    ("pi", "Pi"),
    ("mcode", "MiniMax Code"),
    ("claude-desktop-code", "Claude"),
    ("claude-code", "Claude"),
    ("claude", "Claude"),
];
// Keep these in sync with Android QuestionCard.kt, ApprovalCard.kt, and AsbApi.kt.
pub const OTHER_LIMIT: usize = 2_000;
pub const NEXT_STEP_OTHER_LIMIT: usize = 4_000;
pub const NOTE_LIMIT: usize = 500;
pub const SEND_NOT_READY: &str = "Send, answer each question first";
pub const QUESTION_CLOSED: &str = "This question is closed.";
pub const NEXT_STEP_HELP: &str =
    "The agent gets this as a message from your phone. For risky steps it can still ask on the PC.";
pub const NEXT_STEP_UNAVAILABLE: &str = "Open the session on the PC to answer.";
pub const REPLACED_REQUEST: &str = "Replaced by a newer request.";
pub const HOOK_CLOSED_TEXTS: [&str; 2] = ["This question is closed.", "This request is closed."];
pub const ANSWER_NOT_TAKEN: &str = "The PC did not take this answer.";
pub const ANSWERED_ON_PC: &str = "Answered on the PC";
/// The card states in which the choices cannot change.
pub const ANSWER_LOCKED: [&str; 4] = ["sending", "sent", "closed", "replaced"];
/// The error text of a route that the engine does not have, or that is off.
pub const ROUTE_NOT_AVAILABLE: &str = "Route is not available.";

/// The text without control characters: the engine refuses them except a newline and a tab.
pub fn clean_other(text: &str) -> String {
    text.chars().filter(|char| (*char >= ' ' || matches!(char, '\n' | '\t')) && *char != '\u{7f}').collect()
}

/// The answer items for the body, as `QuestionCard.answers` on Android, or `None` while a question has no valid answer.
pub fn question_answers(question: &Row, selected: &[Vec<String>], other: &[String]) -> Option<Vec<Value>> {
    let items = question.get("questions").and_then(Value::as_array)?;
    let answer = |((item, labels), text): ((&Value, &Vec<String>), &String)| {
        let allows_other = item.get("allowOther").is_none_or(py::truthy);
        let text = Some(clean_other(text)).filter(|text| allows_other && !py::strip(text).is_empty());
        let count = labels.len() + usize::from(text.is_some());
        let is_valid = if item.get("multiSelect").is_some_and(py::truthy) { count >= 1 } else { count == 1 };
        is_valid.then(|| match text {
            Some(text) => json!({ "selected": labels, "other": text }),
            None => json!({ "selected": labels }),
        })
    };
    items.iter().zip(selected).zip(other).map(answer).collect()
}

/// The card state after an answer, as `postAnswer` on Android.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerOutcome {
    Sent,
    Closed,
    Replaced,
    Off,
    Refused,
    /// A refusal in the words of the PC. An approval card does not show it.
    Text(String),
    /// A failure that Android throws.
    Error(String),
}

/// `error` is `None` or `<HTTP code>:<engine text>` (code 0: no reply).
pub fn answer_outcome(error: Option<&str>, is_next_step: bool) -> AnswerOutcome {
    let Some(error) = error else { return AnswerOutcome::Sent };
    let (code, detail) = error.split_once(':').unwrap_or((error, ""));
    match code {
        "409" if detail == REPLACED_REQUEST => AnswerOutcome::Replaced,
        "409" if is_next_step || !detail.is_empty() && !HOOK_CLOSED_TEXTS.contains(&detail) => {
            AnswerOutcome::Text(detail.into())
        }
        "409" => AnswerOutcome::Closed,
        "400" => AnswerOutcome::Refused,
        "404" if detail == ROUTE_NOT_AVAILABLE => AnswerOutcome::Off,
        "404" => AnswerOutcome::Closed,
        "429" if is_next_step => AnswerOutcome::Text(detail.into()),
        _ => AnswerOutcome::Error(if detail.is_empty() { ANSWER_NOT_TAKEN } else { detail }.into()),
    }
}

/// The labels of the outlined (deny) and the filled (allow) button of an approval.
pub fn approval_labels(approval: &Row) -> (&str, &str) {
    if approval.text("kind") == "plan" {
        return ("Keep planning", "Approve plan");
    }
    let allow = approval.text("allowLabel");
    ("Deny", if allow.is_empty() { "Allow once" } else { allow })
}

/// The first mix of the accent into the background with this contrast, as `selectedOptionColor` on Android. The chat uses 1.7, and 1.3 for
/// an option that is off.
pub fn selected_option_color(background: &str, accent: &str, minimum_contrast: f64) -> String {
    (0..=100)
        .map(|percent| mix_color(background, accent, f64::from(percent) / 100.0))
        .find(|value| contrast(value, background) >= minimum_contrast)
        .unwrap_or_else(|| accent.into())
}

/// The counter and the warning below a draft.
pub fn draft_notes(count: usize, limit: usize) -> (String, String) {
    let grouped = |number: usize| format_count(number as i64);
    let mut counter = String::new();
    if count >= limit * 9 / 10 {
        counter = format!("{} / {}", grouped(count), grouped(limit));
    }
    if count == limit {
        counter += " · Limit reached";
    }
    let warning =
        if count > limit { format!("Shorten to {} characters to send.", grouped(limit)) } else { String::new() };
    (counter, warning)
}

fn is_tool(turn: &Value) -> bool {
    turn.get("role").and_then(Value::as_str) == Some("tool")
}

/// The places of the turns that are no tool call.
fn turn_places(turns: &[Value]) -> Vec<usize> {
    (0..turns.len()).filter(|index| !is_tool(&turns[*index])).collect()
}

/// The turns that rolled out of the polling window after the user asked for older pages: they stay.
pub fn chat_moved<'a>(previous: &'a [Value], turns: &[Value]) -> &'a [Value] {
    let places = turn_places(previous);
    let new: Vec<&Value> = turns.iter().filter(|turn| !is_tool(turn)).collect();
    let common = (1..=places.len().min(new.len())).rev().find(|size| {
        let end = &places[places.len() - size..];
        end.iter().map(|index| &previous[*index]).eq(new[..*size].iter().copied())
    });
    common.map_or(&[], |size| &previous[..places[places.len() - size]])
}

/// The older turns, their cursor, and whether the PC has more turns, with at most `CHAT_HISTORY_LIMIT` turns in all.
pub fn fit_chat_history<'a>(
    prefix: &'a [Value],
    latest: &[Value],
    cursor: Option<&'a str>,
    more: bool,
) -> (&'a [Value], Option<&'a str>, bool) {
    let places = turn_places(prefix);
    let count = places.len() + turn_places(latest).len();
    if count < CHAT_HISTORY_LIMIT {
        return (prefix, cursor, more);
    }
    let drop = count - CHAT_HISTORY_LIMIT;
    if drop == 0 {
        return (prefix, None, more || cursor.is_some_and(|cursor| !cursor.is_empty()));
    }
    (places.get(drop).map_or(&[], |start| &prefix[*start..]), None, true)
}

/// An entry of the chat: one turn, or the tool calls that follow each other.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatEntry {
    Turn(Value),
    Tools(Vec<Value>),
}

pub fn chat_entries(turns: &[Value]) -> Vec<ChatEntry> {
    turns
        .chunk_by(|a, b| is_tool(a) && is_tool(b))
        .map(|run| if is_tool(&run[0]) { ChatEntry::Tools(run.to_vec()) } else { ChatEntry::Turn(run[0].clone()) })
        .collect()
}

pub fn chat_run_label(run: &[Value]) -> String {
    let one = Value::from(1);
    let calls = |item: &'_ Value| {
        let more = item.get("more").filter(|more| py::truthy(more) && py::float_of(more).is_some());
        more.unwrap_or(&one).clone()
    };
    // A group member can send whole numbers up to 2^53, and their sum has no `f64`.
    let whole = |sum: i128, item| sum.checked_add(py::repr(&calls(item)).parse().ok()?);
    let count = run.iter().try_fold(0, whole).map_or_else(
        || py::float_text(run.iter().filter_map(|item| py::float_of(&calls(item))).sum()),
        |count| count.to_string(),
    );
    let mut text = if matches!(&*count, "1" | "1.0") { "1 tool call".into() } else { format!("{count} tool calls") };
    for state in ["failed", "stopped"] {
        let number = run.iter().filter(|item| item.get("state").and_then(Value::as_str) == Some(state)).count();
        if number > 0 {
            text += &format!(", {number} {state}");
        }
    }
    text
}

pub fn chat_body(turn: &Row) -> &str {
    // Only older records and answers to a next-step question start with the owner line.
    let text = turn.text("text");
    if turn.truthy("fromPhone") && text.starts_with("[Sent from the owner's phone") {
        text.split_once('\n').map_or("", |(_, body)| body)
    } else {
        text
    }
}

/// Whether a turn is from the user. The tool calls of a [`ChatEntry::Tools`] are not.
pub fn chat_mine(turn: &Row) -> bool {
    turn.truthy("fromPhone") || turn.text("role") == "user"
}

/// Whether a poll has a new reply, as `hasNewChatReply` on Android: a poll that only drops old turns, adds owner turns, or changes tools has none.
pub fn chat_new_reply(previous: &[Value], turns: &[Value]) -> bool {
    let mut old: Vec<&Value> = previous.iter().collect();
    let is_reply = |turn: &&Value| {
        turn.as_object()
            .is_some_and(|turn| matches!(turn.text("role"), "peer" | "assistant") && !turn.truthy("fromPhone"))
    };
    turns.iter().filter(is_reply).any(|turn| match old.iter().position(|known| *known == turn) {
        Some(index) => {
            old.remove(index);
            false
        }
        None => true,
    })
}

/// The body of an open request: the optional target and Wayland activation token, or `None` when neither is there. The caller gives the text
/// of `get_startup_notify_id` only for a `GdkWaylandDisplay`; the engine takes only printable ASCII with no space.
pub fn activation_body(token: Option<&str>, via: Option<&str>) -> Option<Vec<u8>> {
    let mut body = Map::new();
    if let Some(via) = via.filter(|via| !via.is_empty()) {
        body.insert("via".into(), via.into());
    }
    let is_token = |token: &&str| {
        // The `$` of the baseline pattern lets one newline at the end through.
        let text = token.strip_suffix('\n').unwrap_or(token);
        (1..=256).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_graphic())
    };
    if let Some(token) = token.filter(is_token) {
        body.insert("activationToken".into(), token.into());
    }
    (!body.is_empty()).then(|| py::json_dumps(&body.into()).into_bytes())
}
