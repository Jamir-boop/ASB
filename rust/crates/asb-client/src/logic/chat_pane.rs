//! The chat pane without widgets: its turns, the sent messages, and the texts of the head and of the composer.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{Value, json};

use super::activity_text::format_count;
use super::cards::ellipsis::card_title;
use super::cards::{is_true, state_word};
use super::chat_rules::{
    AGY_MESSAGE_LIMIT, CHAT_APPS, CHAT_EMPTY, CHAT_HISTORY_LIMIT, CHAT_OLDER, ChatEntry, MESSAGE_FAILED, MESSAGE_LIMIT,
    MESSAGE_REFUSED_NOT_LIVE, MESSAGE_SENDING, MESSAGE_SENT, MESSAGE_SENT_AT_PROMPT, MESSAGE_SENT_WORKING,
    SEND_ONLY_NOTE, chat_body, chat_entries, chat_mine, chat_moved, chat_new_reply, draft_notes, fit_chat_history,
};
use super::py;
use super::row::{Row, RowRead};

/// Where a sent message is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Sending,
    Sent,
    Failed,
    /// The engine did not confirm it.
    Unknown,
}

impl Delivery {
    /// The user can send the message again, edit it, or dismiss it.
    pub fn has_failed(self) -> bool {
        matches!(self, Self::Failed | Self::Unknown)
    }
}

/// A message that the user sent and that the transcript does not have yet
#[derive(Debug)]
pub struct SentItem {
    pub text: String,
    /// The same ID goes with each retry, so the session gets the message once.
    pub message_id: String,
    /// A whole number as in the transcript, so the key of the text stays when its turn comes.
    pub at_ms: i64,
    /// The time of the last turn before the message
    pub after: f64,
    pub delivery: Cell<Delivery>,
    pub reason: RefCell<Option<String>>,
}

impl SentItem {
    pub fn new(text: String, message_id: String, now_ms: f64, latest: &[Value]) -> Self {
        let after = latest.iter().map(turn_time).reduce(f64::max).unwrap_or(-1.0);
        let (delivery, reason) = (Cell::new(Delivery::Sending), RefCell::default());
        Self { text, message_id, at_ms: now_ms as i64, after, delivery, reason }
    }

    pub fn body(&self) -> Value {
        json!({ "messageId": self.message_id, "text": self.text })
    }

    /// Takes the result of the request.
    pub fn take_result(&self, error: Option<&str>) {
        self.delivery.set(match error {
            None | Some("") => Delivery::Sent,
            Some(MESSAGE_FAILED | "Not confirmed. Try again: the session gets it only once.") => Delivery::Unknown,
            Some(_) => Delivery::Failed,
        });
        let reason = error.map(|error| match error {
            "Open the session on the PC to send a message." => MESSAGE_REFUSED_NOT_LIVE,
            error => error,
        });
        self.reason.replace(reason.map(Into::into));
    }
}

/// The sent messages of a session. They stay when the pane closes.
pub type Outbox = Rc<RefCell<Vec<Rc<SentItem>>>>;

/// What the board keeps of each chat
#[derive(Debug, Default)]
pub struct ChatMemory {
    pub outboxes: RefCell<HashMap<String, Outbox>>,
    pub drafts: RefCell<HashMap<String, String>>,
}

impl ChatMemory {
    pub fn outbox(&self, identity: &str) -> Outbox {
        self.outboxes.borrow_mut().entry(identity.into()).or_default().clone()
    }
}

/// Adds a sent message. The oldest one goes over the limit.
pub fn add_sent(outbox: &Outbox, item: Rc<SentItem>) {
    let mut items = outbox.borrow_mut();
    items.push(item);
    let extra = items.len().saturating_sub(CHAT_HISTORY_LIMIT);
    items.drain(..extra);
}

fn turn_time(turn: &Value) -> f64 {
    turn.get("atMs").and_then(Value::as_f64).unwrap_or(0.0)
}

/// Takes away each sent message that the transcript has. `true` when one goes.
pub fn settle_sent(outbox: &Outbox, turns: &[Value]) -> bool {
    let mut owner: Vec<(f64, String, bool)> = turns
        .iter()
        .filter_map(Value::as_object)
        .filter(|turn| chat_mine(turn))
        .map(|turn| {
            let time = turn.millis("atMs").unwrap_or(0.0);
            (time, py::split_whitespace_join(chat_body(turn)), turn.truthy("cut"))
        })
        .collect();
    let mut items = outbox.borrow_mut();
    let count = items.len();
    items.retain(|item| {
        if !matches!(item.delivery.get(), Delivery::Sent | Delivery::Unknown) {
            return true;
        }
        let sent = py::split_whitespace_join(&item.text);
        let is_same = |(at, text, is_cut): &(f64, String, bool)| {
            *at > item.after && (sent == *text || *is_cut && text.contains(py::first_chars(&sent, 200)))
        };
        let found = owner.iter().position(is_same);
        found.map(|index| owner.remove(index)).is_none()
    });
    items.len() != count
}

/// The turns of the pane
#[derive(Debug, Default)]
pub struct Turns {
    /// The turns of the last poll. `None` before the first one.
    pub latest: Option<Vec<Value>>,
    /// The older turns that the user asked for
    pub prefix: Vec<Value>,
    /// The next older page
    pub cursor: Option<String>,
    /// The PC has more turns.
    pub has_more: bool,
}

/// A reply of the chat route
#[derive(Debug, PartialEq)]
pub struct Page {
    pub turns: Vec<Value>,
    pub older: Option<String>,
    pub has_more: bool,
}

impl Page {
    /// The error line of a reply that has no turns. The engine checks each reply of another machine, so none comes.
    pub fn of(mut reply: Value) -> Result<Self, String> {
        let Some(Value::Array(turns)) = reply.get_mut("turns").map(Value::take) else {
            return Err("KeyError: 'turns'".into());
        };
        if !turns.iter().all(|turn| turn.get("role").is_some_and(Value::is_string)) {
            return Err("KeyError: 'role'".into());
        }
        let older = reply.get("older").and_then(Value::as_str).filter(|older| !older.is_empty()).map(Into::into);
        Ok(Self { turns, older, has_more: reply.get("more").is_some_and(py::truthy) })
    }
}

impl Turns {
    /// Takes the page before the oldest turn. An error line when the session took only messages for some time during the read: the pane has no newest
    /// turns then.
    pub fn take_older(&mut self, page: Page) -> Result<(), &'static str> {
        self.prefix.splice(..0, page.turns);
        (self.cursor, self.has_more) = (page.older, page.has_more);
        if self.latest.is_none() {
            return Err("TypeError: 'NoneType' object is not iterable");
        }
        self.fit();
        Ok(())
    }

    /// Takes the turns of a poll. `true` when they have a new reply.
    pub fn take_latest(&mut self, page: Page) -> bool {
        let mut has_new_reply = false;
        if let Some(latest) = self.latest.as_ref().filter(|latest| **latest != page.turns) {
            has_new_reply = chat_new_reply(latest, &page.turns);
            if !self.prefix.is_empty() {
                self.prefix.extend_from_slice(chat_moved(latest, &page.turns));
            }
        }
        self.latest = Some(page.turns);
        if self.prefix.is_empty() {
            (self.cursor, self.has_more) = (page.older, page.has_more);
        }
        self.fit();
        has_new_reply
    }

    fn fit(&mut self) {
        let latest = self.latest.as_deref().unwrap_or_default();
        let (prefix, cursor, has_more) = fit_chat_history(&self.prefix, latest, self.cursor.as_deref(), self.has_more);
        let (dropped, cursor) = (self.prefix.len() - prefix.len(), cursor.map(Into::into));
        (self.cursor, self.has_more) = (cursor, has_more);
        self.prefix.drain(..dropped);
    }

    /// The entries that the pane shows: at most `CHAT_HISTORY_LIMIT` turns with the sent messages.
    pub fn entries(&self, sent: &[Rc<SentItem>]) -> Vec<PaneEntry> {
        let turns = [&self.prefix[..], self.latest.as_deref().unwrap_or_default()].concat();
        let is_turn = |index: &usize| turns[*index].get("role").and_then(Value::as_str) != Some("tool");
        let places: Vec<usize> = (0..turns.len()).filter(is_turn).collect();
        let extra = (places.len() + sent.len()).saturating_sub(CHAT_HISTORY_LIMIT);
        let start = if extra == 0 { 0 } else { places.get(extra).copied().unwrap_or(turns.len()) };
        let sent = &sent[extra.saturating_sub(places.len())..];
        let shown = chat_entries(&turns[start..]).into_iter().map(PaneEntry::Shown);
        shown.chain(sent.iter().cloned().map(PaneEntry::Sent)).collect()
    }

    /// The line above the turns
    pub fn note(&self, has_entries: bool, has_cards: bool) -> &'static str {
        if self.latest.is_some() && !has_entries && !has_cards {
            CHAT_EMPTY
        } else if self.has_more && self.cursor.is_none() {
            CHAT_OLDER
        } else {
            ""
        }
    }
}

/// An entry of the pane
#[derive(Clone, Debug)]
pub enum PaneEntry {
    Shown(ChatEntry),
    Sent(Rc<SentItem>),
}

impl PartialEq for PaneEntry {
    /// A sent message stays the same entry while its state changes: its line stands above the text field.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Shown(one), Self::Shown(other)) => one == other,
            (Self::Sent(one), Self::Sent(other)) => Rc::ptr_eq(one, other),
            _ => false,
        }
    }
}

/// What the block of a turn shows
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnText {
    pub sender: String,
    pub is_mine: bool,
    pub body: String,
    /// The PC has the rest of the text.
    pub is_cut: bool,
    /// The same text for the same turn, for its code blocks
    pub key: String,
}

impl PaneEntry {
    pub fn tools(&self) -> Option<&[Value]> {
        match self {
            Self::Shown(ChatEntry::Tools(run)) => Some(run),
            _ => None,
        }
    }

    pub fn is_assistant(&self) -> bool {
        matches!(self, Self::Shown(ChatEntry::Turn(turn)) if turn.get("role").and_then(Value::as_str) == Some("assistant"))
    }

    /// A turn of the user
    pub fn is_mine(&self) -> bool {
        match self {
            Self::Shown(ChatEntry::Turn(turn)) => turn.as_object().is_some_and(chat_mine),
            Self::Shown(ChatEntry::Tools(_)) => false,
            Self::Sent(_) => true,
        }
    }

    /// `None` for tool calls
    pub fn turn(&self, provider: &str) -> Option<TurnText> {
        let key = |at: &Value, role: &str, text: &str| json!([at, role, text]).to_string();
        let turn = match self {
            Self::Sent(item) => {
                return Some(TurnText {
                    sender: "You".into(),
                    is_mine: true,
                    body: item.text.clone(),
                    is_cut: false,
                    key: key(&item.at_ms.into(), "user", &item.text),
                });
            }
            Self::Shown(ChatEntry::Turn(turn)) => turn.as_object()?,
            Self::Shown(ChatEntry::Tools(_)) => return None,
        };
        let (role, is_mine) = (turn.text("role"), chat_mine(turn));
        let app = || CHAT_APPS.iter().find(|(name, _)| *name == provider).map_or("Assistant", |(_, app)| *app);
        let sender = match (is_mine, role, turn.text("name")) {
            (true, ..) => "You".into(),
            (_, "assistant", _) => app().into(),
            (_, _, "") => "Peer".into(),
            (_, _, name) => format!("Peer · {name}"),
        };
        Some(TurnText {
            sender,
            is_mine,
            body: chat_body(turn).into(),
            is_cut: turn.truthy("cut"),
            key: key(turn.get("atMs").unwrap_or(&Value::Null), role, turn.text("text")),
        })
    }
}

/// The line of a tool call: its word and its text
pub fn tool_text(item: &Row, is_stale: bool) -> String {
    let word = match item.text("state") {
        "running" if is_stale => "Last seen running",
        "running" => "Running",
        "failed" => "Failed",
        "stopped" => "Stopped",
        _ => "",
    };
    [word, item.text("text")].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

pub fn tool_icon(state: &str) -> &'static str {
    match state {
        "failed" => "dialog-warning-symbolic",
        "stopped" => "window-close-symbolic",
        "running" => "content-loading-symbolic",
        _ => "object-select-symbolic",
    }
}

/// The value of a key. `null` is as a missing key.
pub fn field<'a>(row: &'a Row, key: &str) -> Option<&'a Value> {
    row.get(key).filter(|value| !value.is_null())
}

/// The name of the machine of a session
pub fn machine_name(row: &Row) -> &str {
    let name = row.text("machineName");
    if name.is_empty() { "another machine" } else { name }
}

/// The title and the line below it
pub fn head_texts(row: &Row) -> (String, String) {
    let title = row.text("title");
    let title = card_title(if title.is_empty() { "Chat" } else { title });
    (title, format!("on {} · {}", machine_name(row), state_word(row)))
}

/// ASB cannot read the chat, but the session takes messages.
pub fn is_send_only(row: &Row) -> bool {
    row.text("provider") == "antigravity" && !is_true(row, "chat") && is_true(row, "canMessage")
}

pub fn message_limit(row: &Row) -> usize {
    if matches!(row.text("provider"), "antigravity" | "mcode") { AGY_MESSAGE_LIMIT } else { MESSAGE_LIMIT }
}

/// The text field and its lines
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Composer {
    /// The session takes messages.
    pub is_enabled: bool,
    /// The line below the turns, for example why the session takes no messages
    pub note: String,
    pub counter: String,
    pub counter_label: String,
    pub is_at_limit: bool,
    pub warning: String,
    pub can_send: bool,
    pub entry_label: String,
}

impl Composer {
    /// `count` is the length of the draft in characters.
    pub fn new(row: &Row, count: usize, sent: &[Rc<SentItem>]) -> Self {
        let (is_only, machine, limit) = (is_send_only(row), machine_name(row), message_limit(row));
        let is_enabled = is_true(row, "canMessage") && (is_true(row, "chat") || is_only);
        // Android shows no composer without messages, only the reason line.
        let note = match (is_enabled, row.text("messageReason")) {
            (true, _) => if is_only { SEND_ONLY_NOTE } else { "" }.into(),
            (_, "not-live") => format!("Open this session on {machine} to reply."),
            (_, "relay") => "The ASB message relay is not running on the PC.".into(),
            _ => "This session cannot get messages.".into(),
        };
        let (counter, warning) = draft_notes(count, limit);
        let is_busy = sent.last().is_some_and(|item| item.delivery.get() != Delivery::Sent);
        Self {
            is_enabled,
            note,
            counter_label: if count == limit {
                format!("{} character limit reached", format_count(limit as i64))
            } else {
                counter.clone()
            },
            counter,
            is_at_limit: count >= limit,
            can_send: is_enabled && !is_busy && warning.is_empty(),
            warning,
            entry_label: format!("Message to {machine}"),
        }
    }
}

/// The line of the last sent message
pub fn delivery_text(sent: Option<&SentItem>, row: &Row) -> String {
    let Some(sent) = sent else { return String::new() };
    match sent.delivery.get() {
        Delivery::Sending => MESSAGE_SENDING.into(),
        // Android Composer.note: a failure shows the engine's text, else MESSAGE_FAILED.
        Delivery::Failed | Delivery::Unknown => {
            sent.reason.borrow().clone().filter(|reason| !reason.is_empty()).unwrap_or_else(|| MESSAGE_FAILED.into())
        }
        Delivery::Sent if is_send_only(row) => MESSAGE_SENT_AT_PROMPT.into(),
        Delivery::Sent if row.text("state") == "working" => MESSAGE_SENT_WORKING.into(),
        Delivery::Sent => MESSAGE_SENT.into(),
    }
}
