//! The shared bodies of the Bridge tools: the arguments, results, limits, and error texts are the same for Codex, agy, mcode, OpenCode, and Pi.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::io;
use std::sync::LazyLock;

use asb_core::js::to_iso_string;
use asb_core::path::resolve_here;
use asb_core::platform::{Env, Platform};
use serde_json::{Value, json};

use crate::bridge::{Bridge, SendResult};
use crate::engine_client::{ListedReference, engine_runtime, list_references, remote_peers};
use crate::outbound::reference_schema;
use crate::peer::{MAX_LINE_LENGTH, SendError, peers};
use crate::zod::{self, Field, Schema, TextRule};

/// `listSessionsInput`
pub static LIST_SESSIONS_INPUT: LazyLock<Schema> = LazyLock::new(|| {
    let part = Schema::Text(vec![TextRule::Min(1), TextRule::Max(128)]);
    Schema::Object(vec![("nameContains", Field::Optional(part))])
});

/// `sendMessageInput`
pub static SEND_MESSAGE_INPUT: LazyLock<Schema> = LazyLock::new(|| {
    let text = Schema::Text(vec![TextRule::Min(1), TextRule::Max(MAX_LINE_LENGTH)]);
    Schema::Object(vec![
        ("sessionId", Field::Optional(zod::text())),
        ("reference", Field::Optional(zod::text())),
        ("text", Field::Optional(text)),
        ("notify_when_idle", Field::Default(Schema::Bool, Value::Bool(false))),
    ])
});

/// The app of a registry row.
pub fn agent_label(entrypoint: Option<&str>) -> &'static str {
    match entrypoint {
        Some("codex-asb-bridge") => "codex",
        Some("opencode-asb-bridge") => "opencode",
        Some("agy-asb-bridge") => "agy",
        Some("pi-asb-bridge") => "pi",
        Some("mcode-asb-bridge") => "mcode",
        _ => "claude",
    }
}

/// The time in whole seconds. A time after the year 9999 is an error for the whole list.
fn seconds(ms: f64) -> io::Result<String> {
    let time = to_iso_string(ms).ok_or_else(|| io::Error::other("Invalid Date"))?;
    Ok(format!("{}Z", &time[..time.len() - ".000Z".len()]))
}

/// A status with 5 messages at most, and with no `null` in them: each tool call gives this to the model.
pub fn brief(mut status: Value) -> Value {
    if let Some(Value::Array(messages)) = status.get_mut("messages") {
        messages.truncate(5);
        for row in messages.iter_mut().filter_map(Value::as_object_mut) {
            row.retain(|_, value| !value.is_null());
        }
    }
    status
}

fn with_reference(mut session: Value, reference: Option<&ListedReference>) -> Value {
    match reference {
        Some(ListedReference::Reference { reference, full_reference }) => {
            session["reference"] = json!(reference);
            if let Some(full) = full_reference {
                session["fullReference"] = json!(full);
            }
        }
        Some(ListedReference::Unavailable(reason)) => session["referenceUnavailable"] = json!(reason),
        None => {}
    }
    session
}

/// The sessions that the caller can reach, the newest first, and then the ones on the other machines of the group.
pub async fn list_sessions(
    caller: &str,
    config_dir: &str,
    name_contains: Option<&str>,
    env: &Env,
) -> io::Result<Vec<Value>> {
    // The relay rows stand for sessions on other machines; the engine lists those with their machine.
    let mut local = peers(config_dir)?;
    local.retain(|peer| !peer.is_relay());
    // The rows with no start time are last. The order uses the milliseconds, which the entries do not show.
    local.sort_by(|first, second| {
        let start = |time: Option<f64>| time.unwrap_or(-1.0);
        start(second.started_at).partial_cmp(&start(first.started_at)).unwrap_or(Ordering::Equal)
    });
    let mut rows = Vec::new();
    for peer in local.iter().filter(|peer| peer.session_id != caller) {
        let agent = agent_label(peer.entrypoint.as_deref());
        let mut row = json!({ "sessionId": peer.session_id, "name": peer.name, "agent": agent, "cwd": peer.cwd,
            "status": peer.status });
        if let Some(started_at) = peer.started_at {
            row["startedAt"] = seconds(started_at)?.into();
        }
        rows.push((&peer.session_id, row));
    }
    let (remote, references) = match engine_runtime(env, Platform::CURRENT) {
        Some(runtime) => {
            let config_dir = resolve_here(config_dir)?;
            let (remote, references) =
                tokio::join!(remote_peers(&runtime), list_references(&runtime, caller, &config_dir));
            (remote.unwrap_or_default(), references)
        }
        None => Default::default(),
    };
    let mut listed: Vec<Value> = rows.into_iter().map(|(id, row)| with_reference(row, references.get(id))).collect();
    // A send by session ID goes to the local session, so an entry with a known ID is reachable only by its reference.
    let seen: HashSet<&str> = local.iter().map(|peer| &*peer.session_id).chain([caller]).collect();
    for peer in remote {
        let reference = references.get(&format!("{}:{}", peer.machine_id, peer.session_id));
        if seen.contains(&*peer.session_id) && !matches!(reference, Some(ListedReference::Reference { .. })) {
            continue;
        }
        let name = format!("{}-{}", peer.machine_name, peer.name);
        let row = json!({ "sessionId": peer.session_id, "name": name, "agent": peer.agent, "status": peer.status,
            "remote": true, "machine": peer.machine_name });
        listed.push(with_reference(row, reference));
    }
    if let Some(part) = name_contains.map(str::to_lowercase) {
        listed.retain(|row| row["name"].as_str().is_some_and(|name| name.to_lowercase().contains(&part)));
    }
    Ok(listed)
}

/// The target of `send_message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendTarget {
    Session(String),
    Reference(String),
}

/// The checked arguments of `send_message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendMessage {
    pub target: SendTarget,
    pub text: Option<String>,
    pub notify_when_idle: bool,
}

/// Checks the arguments of `send_message`. The caller finds its Bridge only after this, so a refused call reads and sends nothing.
pub fn send_message_input(arguments: &Value) -> io::Result<SendMessage> {
    static SESSION: LazyLock<Schema> = LazyLock::new(zod::uuid);
    static REFERENCE: LazyLock<Schema> = LazyLock::new(reference_schema);
    let input = SEND_MESSAGE_INPUT.parse(Some(arguments))?;
    let (session, reference) = (input.get("sessionId"), input.get("reference"));
    if session.is_some_and(|session| SESSION.fit(session).is_none()) {
        return Err(io::Error::other(
            "Input validation error: sessionId must be a UUID from list_sessions. Nothing sent.",
        ));
    }
    if reference.is_some_and(|reference| REFERENCE.fit(reference).is_none()) {
        return Err(io::Error::other(
            "Input validation error: reference must be a session reference (asb:<m>/<h> or asb:1/...). Nothing sent.",
        ));
    }
    let target = match (input["sessionId"].as_str(), input["reference"].as_str()) {
        (Some(session), None) => SendTarget::Session(session.to_owned()),
        (None, Some(reference)) => SendTarget::Reference(reference.to_owned()),
        _ => return Err(io::Error::other("Give exactly one of sessionId or reference.")),
    };
    Ok(SendMessage {
        target,
        text: input["text"].as_str().map(str::to_owned),
        notify_when_idle: input["notify_when_idle"] == true,
    })
}

/// The short status of a Bridge.
pub fn status_brief(bridge: &Bridge) -> io::Result<Value> {
    Ok(brief(bridge.status()?))
}

/// Validates `send_message` arguments before resolving `get_bridge`, then dispatches to `send_message` or `send_reference`.
pub async fn send_message(
    arguments: &Value,
    get_bridge: impl FnOnce() -> io::Result<Bridge>,
) -> Result<SendResult, SendError> {
    let parsed = send_message_input(arguments)?;
    let bridge = get_bridge()?;
    match parsed.target {
        SendTarget::Session(session_id) => {
            bridge.send_message(&session_id, parsed.text.as_deref(), parsed.notify_when_idle).await
        }
        SendTarget::Reference(reference) => {
            bridge.send_reference(&reference, parsed.text.as_deref(), parsed.notify_when_idle).await
        }
    }
}
