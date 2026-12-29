//! What the copy button of a card copies, and the wheel that changes the choice of a button.

use serde_json::Value;

use crate::logic::py;
use crate::logic::row::{Row, RowRead};

/// A kind of copy with its texts and its icon
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyKind {
    pub name: &'static str,
    pub word: &'static str,
    pub done: &'static str,
    pub icon: &'static str,
    pub object: &'static str,
    pub caption: &'static str,
}

pub const COPY_KINDS: [CopyKind; 2] = [
    CopyKind {
        name: "absolute",
        word: "Absolute",
        done: "Absolute session copied",
        icon: "asb-globe-symbolic",
        object: "absolute reference",
        caption: "Absolute: with ASB, any machine",
    },
    CopyKind {
        name: "name",
        word: "Name",
        done: "Name copied",
        icon: "asb-name-symbolic",
        object: "name",
        caption: "Name: the session title",
    },
];
/// The description of a focused card button: the keys that change its choice.
pub const COPY_KIND_KEYS: &str = "Alt+Up or Alt+Down changes the kind.";
pub const MUTE_TIME_KEYS: &str = "Alt+Up or Alt+Down changes the time.";

pub fn validate_copy_kind(value: &Value) -> Result<&'static str, String> {
    let kind = COPY_KINDS.iter().find(|kind| value.as_str() == Some(kind.name));
    kind.map(|kind| kind.name).ok_or_else(|| "Copy kind must be Absolute or Name.".into())
}

/// Printable ASCII with no space or line break; the engine checks the grammar.
pub fn safe_copy_line(text: &str) -> bool {
    (1..=384).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The full reference of a session, or the reason why there is none.
pub fn absolute_reference(row: &Row) -> Result<String, String> {
    let reference = ["compactReference", "reference"].into_iter().map(|key| row.text(key));
    if let Some(reference) = reference.into_iter().find(|text| safe_copy_line(text)) {
        return Ok(reference.into());
    }
    let is_new_engine =
        ["reference", "referenceUnavailable", "compactReference"].iter().any(|key| row.contains_key(*key));
    let machine = row.get("machineName").filter(|name| py::truthy(name)).map_or("".into(), py::str_of);
    // The board text of each dashboard referenceUnavailable code
    Err(match row.text("referenceUnavailable") {
        _ if !is_new_engine => "The ASB engine is older. Quit ASB and start it again.".into(),
        "unknown-source" if row.get("remote") == Some(&Value::Bool(true)) => {
            format!("{machine} did not send the profile of this session.")
        }
        "no-machine-identity" => "This computer has no ASB machine ID. Run asb doctor.".into(),
        "unknown-source" => "ASB does not know the profile of this session.".into(),
        "invalid-app-id" => "This session has an ID in a form that ASB does not know.".into(),
        "unsupported-type" => "This version of ASB does not know this app. Update ASB on this machine.".into(),
        "old-peer" => format!("{machine} has an older ASB. Update ASB on that machine."),
        "ambiguous-source" => "More than one profile reads this session. ASB cannot pick one.".into(),
        _ => "ASB cannot make a full reference for this session.".into(),
    })
}

/// The text that a copy of this kind (`CopyKind::name`) gives, or the reason why there is none.
pub fn card_copy(row: &Row, kind: &str) -> Result<String, String> {
    if kind != "name" {
        return absolute_reference(row);
    }
    let name = py::split_whitespace_join(row.text("title"));
    if matches!(name.as_str(), "" | "Untitled session" | "Untitled remote session") {
        return Err("This session has no name.".into());
    }
    Ok(name)
}

pub const COPY_REST_S: f64 = 0.25;

/// True after the pointer has rested on the copy button for 250 ms.
pub fn copy_rest_ready(rested_at: Option<f64>, now: f64) -> bool {
    rested_at.is_some_and(|rested_at| now - rested_at >= COPY_REST_S)
}

/// The kind switch takes the wheel only after that rest, or while the tag shows.
pub fn copy_wheel_captured(rested_at: Option<f64>, now: f64, is_tag_shown: bool, has_keyboard_focus: bool) -> bool {
    has_keyboard_focus || is_tag_shown || copy_rest_ready(rested_at, now)
}

/// The sum of the small wheel steps. Each window and each button has its own one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelState {
    /// The time of the last event in s
    pub at: f64,
    pub sum: f64,
    /// The burst of a trackpad can still give its step.
    pub is_armed: bool,
}

impl Default for WheelState {
    fn default() -> Self {
        Self { at: 0.0, sum: 0.0, is_armed: true }
    }
}

/// +1 or -1 for one step of a choice, or 0. A wheel notch steps once; smooth deltas accumulate to one step.
pub fn copy_wheel_step(state: &mut WheelState, delta: f64, now: f64, is_surface: bool) -> isize {
    if delta == 0.0 {
        return 0;
    }
    if is_surface { trackpad_step(state, delta, now) } else { wheel_step(state, delta, now) }
}

fn direction(sum: f64) -> isize {
    if sum > 0.0 { 1 } else { -1 }
}

/// One wheel notch is 1.0. Hi-res wheels send fractions that add up to one notch; a large event is still one step.
fn wheel_step(state: &mut WheelState, delta: f64, now: f64) -> isize {
    if now - state.at > 0.2 || (state.sum > 0.0) != (delta > 0.0) {
        state.sum = 0.0;
    }
    state.at = now;
    state.sum += delta;
    if state.sum.abs() < 1.0 {
        return 0;
    }
    let step = direction(state.sum);
    state.sum -= step as f64;
    if delta.abs() >= 1.0 || state.sum.abs() >= 1.0 {
        state.sum = 0.0;
    }
    step
}

/// A trackpad: one step per burst of smooth deltas.
fn trackpad_step(state: &mut WheelState, delta: f64, now: f64) -> isize {
    if now - state.at > 0.12 {
        *state = WheelState::default();
    }
    state.at = now;
    if !state.is_armed {
        return 0;
    }
    state.sum += delta;
    if state.sum.abs() < 30.0 {
        return 0;
    }
    let step = direction(state.sum);
    *state = WheelState { at: now, sum: 0.0, is_armed: false };
    step
}
