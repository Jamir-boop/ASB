//! The ASB Bridge state of a profile and of a machine, from `GET /api/bridge`.

use std::collections::HashMap;

use serde_json::Value;

use super::app_name;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};

/// How a Bridge state shows
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BridgeState {
    pub name: &'static str,
    pub text: &'static str,
    pub icon: &'static str,
    pub css_class: &'static str,
    /// The words in the line of a machine
    pub phrase: &'static str,
}

const fn state(
    name: &'static str,
    text: &'static str,
    icon: &'static str,
    css_class: &'static str,
    phrase: &'static str,
) -> BridgeState {
    BridgeState { name, text, icon, css_class, phrase }
}

const UNKNOWN: BridgeState = state("unknown", "Unknown", "dialog-question-symbolic", "dim-label", "unknown");
pub const BRIDGE_STATES: [BridgeState; 9] = [
    state("ready", "Ready", "object-select-symbolic", "success", "ready"),
    state("update", "Old version", "software-update-available-symbolic", "warning", "old version"),
    state("hooks", "Hooks not trusted", "dialog-warning-symbolic", "warning", "hooks not trusted"),
    state("off", "Turned off in Codex", "dialog-warning-symbolic", "warning", "turned off"),
    state("nobun", "Codex cannot find Bun", "dialog-error-symbolic", "error", "cannot find Bun"),
    state("missing", "Not installed", "action-unavailable-symbolic", "dim-label", "not installed"),
    state("conflict", "Needs a manual fix", "dialog-error-symbolic", "error", "needs a manual fix"),
    state("old-app", "OpenCode is too old", "dialog-warning-symbolic", "warning", "app too old"),
    UNKNOWN,
];
pub const BRIDGE_NONE_BODY: &str =
    "Install it to let your agents send messages to each other. The board works without it.";
pub const BRIDGE_INSTALL_FAILED: &str = "The install did not work. Output:";

/// The state with this name, else Unknown.
pub fn bridge_state(name: &str) -> &'static BridgeState {
    BRIDGE_STATES.iter().find(|state| state.name == name).unwrap_or(&UNKNOWN)
}

/// ` · 2 live`, or nothing for a value that is not an integer above 0.
fn live_text(row: &Row) -> String {
    let live = row.get("live").filter(|live| py::is_int(live) && py::float_of(live) > Some(0.0));
    live.map_or_else(String::new, |live| format!(" · {} live", py::str_of(live)))
}

pub fn bridge_state_line(app: &Row) -> String {
    let (state, version) = (app.text("state"), app.text("version"));
    let mut text = bridge_state(state).text.to_owned();
    if matches!(state, "ready" | "update") && !version.is_empty() {
        text += &format!(" · {version}");
    }
    text + &live_text(app)
}

pub fn bridge_detail(app: &Row) -> Option<&'static str> {
    Some(match (app.text("provider"), app.text("state")) {
        ("antigravity", "hooks") => "Run asb agent agy-hook install.",
        ("antigravity", "off") => "Turn on asb-bridge in agy.",
        ("antigravity", "nobun") => "Put Bun on PATH, then start a new agy session.",
        ("antigravity", "update") => "Update. New agy sessions use it.",
        ("codex", "update") => "Update, then restart Codex.",
        ("opencode", "update") => "Update, then restart OpenCode.",
        ("claude-desktop-code", "update") => "Update. New Claude sessions use it.",
        (_, "ready" | "update") => return None,
        (_, "hooks") => "In Codex, open Plugins > ASB Bridge, trust both hooks, and restart Codex.",
        (_, "off") => "In Codex, open Plugins > ASB Bridge and turn it on.",
        (_, "nobun") => "Codex cannot start or resume tasks. Make Bun visible to desktop apps, then restart Codex.",
        (_, "missing") => BRIDGE_NONE_BODY,
        (_, "conflict") => "Run asb bridge status in a terminal to see what is in the way.",
        (_, "old-app") => "ASB Bridge needs OpenCode 2.1.2 or later. Update OpenCode.",
        _ => "ASB cannot find the Claude folder of this profile.",
    })
}

pub fn bridge_action(app: &Row) -> Option<&'static str> {
    if app.get("canInstall") != Some(&Value::Bool(true)) {
        return None;
    }
    match app.text("state") {
        "missing" => Some("Install"),
        "update" => Some("Update"),
        _ => None,
    }
}

pub fn bridge_valid(data: &Value) -> bool {
    let has_texts = |row: &Value, keys: &[&str]| keys.iter().all(|key| row.get(key).is_some_and(Value::is_string));
    let is_app = |app: &Value| app.is_object() && has_texts(app, &["sourceId", "label", "state"]);
    let is_machine = |machine: &Value| {
        machine.is_object()
            && has_texts(machine, &["name", "state"])
            && machine.get("isSelf").is_some_and(Value::is_boolean)
            && machine.get("apps").and_then(Value::as_array).is_some_and(|apps| apps.iter().all(is_app))
    };
    data.get("api").is_some_and(|api| py::is_int(api) && api.as_i64() == Some(1))
        && data.get("machines").and_then(Value::as_array).is_some_and(|machines| machines.iter().all(is_machine))
}

/// The Bridge apps of this machine by source ID, from a valid reply.
pub fn bridge_self_apps(data: &Value) -> HashMap<&str, &Row> {
    let mut machines = objects(data.get("machines"));
    let own = machines.find(|machine| machine.truthy("isSelf"));
    objects(own.and_then(|machine| machine.get("apps"))).map(|app| (app.text("sourceId"), app)).collect()
}

/// The objects of a list; no list has none.
pub(in crate::logic) fn objects(value: Option<&Value>) -> impl Iterator<Item = &Row> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object)
}

pub fn machine_bridge_line(machine: &Row) -> String {
    let apps: Vec<&Row> = objects(machine.get("apps")).collect();
    match machine.text("state") {
        "offline" => return "Bridge: not checked while offline".into(),
        "old" => return format!("Bridge: unknown, needs ASB 1.12+{}", live_text(machine)),
        "error" => {
            let error = machine.text("error");
            return format!("Bridge: {}", if error.is_empty() { "ASB cannot check it." } else { error });
        }
        "checking" if apps.is_empty() => return "Bridge: checking…".into(),
        _ => {}
    }
    if apps.is_empty() {
        let is_checking = machine.get("checking") == Some(&Value::Bool(true));
        return if is_checking { "Bridge: checking…" } else { "Bridge: no app profiles" }.into();
    }
    if apps.iter().all(|app| app.text("state") == "missing") {
        return "Bridge: not installed".into();
    }
    // A group member can send a version that is no text.
    let expected = machine.get("expectedVersion").filter(|version| py::truthy(version));
    let part = |app: &&Row| {
        let is_other =
            |version: &&Value| py::truthy(version) && !expected.is_some_and(|other| is_equal(version, other));
        let version = app.get("version").filter(is_other);
        let installed = version.map_or_else(String::new, |version| format!(" {}", py::str_of(version)));
        format!("{}{installed} {}", app.text("label"), bridge_state(app.text("state")).phrase)
    };
    let parts = apps.iter().map(part).collect::<Vec<_>>().join(" · ");
    let expected = expected.map_or_else(String::new, |version| format!(" {}", py::str_of(version)));
    format!("Bridge{expected}: {parts}")
}

/// `a == b` of two versions: in Python, `1`, `1.0`, and `True` are equal, and two whole numbers above 2^53 are equal only with the same digits.
fn is_equal(a: &Value, b: &Value) -> bool {
    let number = |value: &Value| value.as_bool().map(f64::from).or_else(|| py::float_of(value));
    let whole = |value: &Value, number: f64| py::repr(value).parse().unwrap_or(number as i128);
    match (number(a), number(b)) {
        (Some(x), Some(y)) => x == y && whole(a, x) == whole(b, y),
        _ => a == b,
    }
}

/// `Codex · 2 chats`: the app and the status of a profile.
pub fn profile_subtitle(source: &Row) -> String {
    let provider = source.text("provider");
    let status = if !source.truthy("enabled") {
        "Off".into()
    } else if matches!(source.text("status"), "ready" | "ok") {
        let count = source.get("sessionCount").map_or("0".into(), py::str_of);
        format!("{count} chat{}", if source.millis("sessionCount") == Some(1.0) { "" } else { "s" })
    } else {
        py::capitalize(source.get("status").and_then(Value::as_str).unwrap_or("unknown"))
    };
    format!("{} · {status}", app_name(provider).unwrap_or(provider))
}
