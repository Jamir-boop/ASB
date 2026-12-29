//! The requests that change or open a session: their routes and bodies, and what the board does with the answer.

use std::borrow::Borrow;
use std::fmt::Write as _;
use std::rc::Rc;

use serde_json::{Value, json};

use super::times::{DRAWER_CHOICES, MUTE_CHOICES, mute_body};
use super::{is_true, pin_move_body};
use crate::logic::row::{Row, RowRead};

/// `urllib.parse.quote(text, safe="")`
pub fn quote(text: &str) -> String {
    text.bytes().fold(String::new(), |mut quoted, byte| {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) {
            quoted.push(byte.into());
        } else {
            let _ = write!(quoted, "%{byte:02X}");
        }
        quoted
    })
}

pub fn thread_route(identity: &str, action: &str) -> String {
    format!("/api/threads/{}/{action}", quote(identity))
}

/// What the board knows for the body of an action
#[derive(Clone, Copy, Debug)]
pub struct ActionInputs<'a, R> {
    /// The sessions that pass the filters
    pub rows: &'a [R],
    pub mute_for: &'a str,
    pub drawer_for: &'a str,
    /// The card of the session shows Idle.
    pub is_idle: bool,
}

/// The action of the engine for an action of the window, with its body. `None`: a pin at the end of the pins has no move.
pub fn action_request<R: Borrow<Row>>(
    name: &'static str,
    identity: &str,
    inputs: &ActionInputs<R>,
) -> Option<(&'static str, Option<Value>)> {
    let body = match name {
        "pin-up" | "pin-down" => {
            return Some(("move-pin", Some(pin_move_body(inputs.rows, identity, name == "pin-up")?)));
        }
        "mute" => Some(mute_body(&MUTE_CHOICES, inputs.mute_for)),
        "unmute" => Some(json!({})),
        "drawer-in" => Some(mute_body(&DRAWER_CHOICES, inputs.drawer_for)),
        // An Idle card arms the next task. A Working card sends no body, so a late click on it still fails when its task is over.
        "discard-result" => inputs.is_idle.then(|| json!({ "next": true })),
        _ => None,
    };
    Some((name, body))
}

/// The body for a pin that goes before or after another one: the drop is in its lower half, or not.
pub fn drop_body(target: &str, y: f64, height: i32) -> Value {
    json!({ "targetId": target, "placement": if y >= f64::from(height) / 2.0 { "after" } else { "before" } })
}

/// The session that a drag of a pin has
pub fn dragged_pin(value: &str) -> Option<&str> {
    value.strip_prefix(PIN_DRAG).filter(|identity| !identity.is_empty())
}

pub const PIN_DRAG: &str = "asb-pin:";

fn take_pins(row: &mut Row, order: &[Value]) {
    let index = row.get("id").and_then(|identity| order.iter().position(|pin| pin == identity));
    row.insert("pinned".into(), index.is_some().into());
    row.insert("pinIndex".into(), index.map_or(json!(-1), Value::from));
}

/// The list that the cards had at their last new list. A session has one row for this list and the session list until one of them gets
/// another row, so the pins of an answer change both. A row that the session list has no more keeps its pins, and the next list then renders the
/// cards again.
#[derive(Clone, Debug)]
pub struct ShownList {
    pub list: Rc<Row>,
    /// For each session: the session list has the same row.
    is_listed: Vec<bool>,
}

impl ShownList {
    pub fn new(list: Rc<Row>) -> Self {
        let count = list.get("threads").and_then(Value::as_array).map_or(0, Vec::len);
        Self { list, is_listed: vec![true; count] }
    }

    /// The session list has new rows with the same values.
    pub fn keep_old_rows(&mut self) {
        self.is_listed.fill(false);
    }
}

/// The session list after the answer of an action. `takes_thread`: the session of the answer replaces its row.
pub fn answered_list(
    list: &Row,
    mut shown: Option<&mut ShownList>,
    identity: &str,
    reply: &Row,
    takes_thread: bool,
) -> Row {
    fn rows(list: &mut Row) -> impl Iterator<Item = (usize, &mut Row)> {
        let rows = list.get_mut("threads").and_then(Value::as_array_mut).into_iter().flatten().enumerate();
        rows.filter_map(|(index, row)| Some((index, row.as_object_mut()?)))
    }
    let mut list = list.clone();
    let thread = reply.get("thread").and_then(Value::as_object).filter(|thread| takes_thread && !thread.is_empty());
    if let Some(thread) = thread {
        for (index, row) in rows(&mut list).filter(|(_, row)| row.text("id") == identity) {
            row.clone_from(thread);
            if let Some(is_listed) = shown.as_mut().and_then(|shown| shown.is_listed.get_mut(index)) {
                *is_listed = false;
            }
        }
    }
    if let Some(order) = reply.get("pinnedOrder").and_then(Value::as_array) {
        rows(&mut list).for_each(|(_, row)| take_pins(row, order));
        if let Some(ShownList { list, is_listed }) = shown.filter(|shown| shown.is_listed.contains(&true)) {
            rows(Rc::make_mut(list)).filter(|(index, _)| is_listed[*index]).for_each(|(_, row)| take_pins(row, order));
        }
    }
    list
}

/// What a click on a card does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenWay {
    /// The chat pane of the board
    Chat,
    /// The app of the session, or the way of a chip
    App(Option<&'static str>),
    /// ASB cannot open it.
    Refused,
}

pub fn open_way(row: &Row, via: Option<&'static str>) -> OpenWay {
    if row.truthy("remote") && is_true(row, "chat") {
        OpenWay::Chat
    } else if row.truthy("canResume") {
        OpenWay::App(Some("resume"))
    } else if row.truthy("canOpen") {
        OpenWay::App(via)
    } else {
        OpenWay::Refused
    }
}

/// The optional target and Wayland activation token, or `None` when neither is available.
pub fn activation_body(via: Option<&str>, token: Option<&str>) -> Option<Value> {
    let is_token = |token: &&str| (1..=256).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_graphic());
    let mut body = Row::new();
    if let Some(via) = via {
        body.insert("via".into(), via.into());
    }
    if let Some(token) = token.filter(is_token) {
        body.insert("activationToken".into(), token.into());
    }
    (!body.is_empty()).then_some(Value::Object(body))
}
