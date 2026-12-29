//! The shared bodies of the Bridge tools: the arguments, results, limits, and error texts are the same for Codex, agy, mcode, OpenCode, and Pi.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::io;
use std::sync::LazyLock;

use asb_core::js::{Lossless, Units, to_iso_string};
use asb_core::path::resolve_here;
use asb_core::platform::{Env, Platform};
use indexmap::IndexMap;

use crate::bridge::{Bridge, SendResult};
use crate::engine_client::{ListedReference, engine_runtime, list_references, remote_peers};
use crate::outbound::reference_schema;
use crate::peer::{MAX_LINE_LENGTH, SendError, peers};
use crate::zod::{self, Field, Schema, TextRule, text_of, units_of};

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
        ("notify_when_idle", Field::Default(Schema::Bool, Lossless::Bool(false))),
    ])
});

/// The tool texts of an app plugin, by the name of the tool; `app` is the app whose turn an answer enters.
pub fn plugin_tool_descriptions(app: &str) -> [(&'static str, String); 3] {
    [
        ("list_sessions", "List agents here and on other machines of the group (remote: true). Send by reference if an entry has one, else by sessionId. Names, folders, and IDs can repeat: a sessionId goes to the local agent first. Status is idle or busy now only. agent is claude, codex, or opencode. nameContains: part of name.".into()),
        ("send_message", format!("Send text to one agent. Its answer enters the current {app} turn, or starts one if the session is idle. Batch what you say into one message: a rapid burst to one agent is refused. Give sessionId (UUID from list_sessions) or reference (asb:<m>/<h> or asb:1/... as given: exactly that session, on any machine of the group). notify_when_idle alone sends nothing and asks for one idle notice (only for a session on this machine).")),
        ("status", "Show receiver and recent outcomes. It starts at the first turn; no tool restarts it. Check unknown outcomes before resending.".into()),
    ]
}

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

/// The time in whole seconds. As in the baseline, a time that JavaScript cannot show is an error for the whole list.
fn seconds(ms: f64) -> io::Result<Units> {
    let time = to_iso_string(ms).ok_or_else(|| io::Error::other("Invalid Date"))?;
    let end = time.len() - ".000Z".len();
    Ok((&*format!("{}Z", &time[..end])).into())
}

/// A status with 5 messages at most, and with no `null` in them: each tool call gives this to the model.
pub fn brief(status: Lossless) -> Lossless {
    let Lossless::Object(mut status) = status else { return status };
    if let Some(Lossless::Array(messages)) = status.get_mut(&Units::from("messages")) {
        messages.truncate(5);
        for message in messages {
            if let Lossless::Object(row) = message {
                row.retain(|_, value| *value != Lossless::Null);
            }
        }
    }
    Lossless::Object(status)
}

type Session = IndexMap<Units, Lossless>;

fn session(fields: impl IntoIterator<Item = (&'static str, Lossless)>) -> Session {
    fields.into_iter().map(|(key, value)| (key.into(), value)).collect()
}

fn with_reference(mut session: Session, reference: Option<&ListedReference>) -> Session {
    let mut set = |key: &str, text: &str| session.insert(key.into(), Units::from(text).into());
    match reference {
        Some(ListedReference::Reference { reference, full_reference }) => {
            set("reference", reference);
            if let Some(full) = full_reference {
                set("fullReference", full);
            }
        }
        Some(ListedReference::Unavailable(reason)) => {
            set("referenceUnavailable", reason);
        }
        None => {}
    }
    session
}

/// The sessions that the caller can reach, the newest first, and then the ones on the other machines of the group.
pub async fn list_sessions(
    caller: &str,
    config_dir: &str,
    name_contains: Option<&Units>,
    env: &Env,
) -> io::Result<Vec<Lossless>> {
    let text = |text: &str| Lossless::from(Units::from(text));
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
        let mut row = session([
            ("sessionId", text(&peer.session_id)),
            ("name", peer.name.clone().into()),
            ("agent", text(agent_label(peer.entrypoint.as_deref()))),
            ("cwd", peer.cwd.clone().into()),
            ("status", peer.status.clone().into()),
        ]);
        if let Some(started_at) = peer.started_at {
            row.insert("startedAt".into(), seconds(started_at)?.into());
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
    let mut listed: Vec<Session> = rows.into_iter().map(|(id, row)| with_reference(row, references.get(id))).collect();
    // A send by session ID goes to the local session, so an entry with a known ID is reachable only by its reference.
    let seen: HashSet<&str> = local.iter().map(|peer| &*peer.session_id).chain([caller]).collect();
    for peer in remote {
        let reference = references.get(&format!("{}:{}", peer.machine_id, peer.session_id));
        if seen.contains(&*peer.session_id) && !matches!(reference, Some(ListedReference::Reference { .. })) {
            continue;
        }
        let mut name = peer.machine_name.between("", "-").as_slice().to_vec();
        name.extend_from_slice(peer.name.as_slice());
        let row = session([
            ("sessionId", text(&peer.session_id)),
            ("name", Units::from(name).into()),
            ("agent", text(&peer.agent)),
            ("status", peer.status.into()),
            ("remote", Lossless::Bool(true)),
            ("machine", peer.machine_name.into()),
        ]);
        listed.push(with_reference(row, reference));
    }
    if let Some(part) = name_contains.map(Units::to_lower_case) {
        listed.retain(|row| match row.get(&Units::from("name")) {
            Some(Lossless::String(name)) => contains(&name.to_lower_case(), &part),
            _ => false,
        });
    }
    Ok(listed.into_iter().map(Lossless::Object).collect())
}

/// `text.includes(part)`, where `text` can have a lone surrogate too.
fn contains(text: &Units, part: &Units) -> bool {
    part.is_empty() || text.as_slice().windows(part.len()).any(|units| units == part.as_slice())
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
    pub text: Option<Units>,
    pub notify_when_idle: bool,
}

/// Checks the arguments of `send_message`. The caller finds its Bridge only after this, so a refused call reads and sends nothing.
pub fn send_message_input(arguments: &Lossless) -> io::Result<SendMessage> {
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
    let target = match (text_of(&input, "sessionId"), text_of(&input, "reference")) {
        (Some(session), None) => SendTarget::Session(session),
        (None, Some(reference)) => SendTarget::Reference(reference),
        _ => return Err(io::Error::other("Give exactly one of sessionId or reference.")),
    };
    Ok(SendMessage {
        target,
        text: units_of(&input, "text").cloned(),
        notify_when_idle: input.get("notify_when_idle") == Some(&Lossless::Bool(true)),
    })
}

/// `statusBrief(bridge)` from `tools.ts`.
pub fn status_brief(bridge: &Bridge) -> io::Result<Lossless> {
    Ok(brief(bridge.status()?))
}

/// Validates `send_message` arguments before resolving `get_bridge`, then dispatches to `send_message` or `send_reference`.
pub async fn send_message(
    arguments: &Lossless,
    get_bridge: impl FnOnce() -> io::Result<Bridge>,
) -> Result<SendResult, SendError> {
    let parsed = send_message_input(arguments)?;
    let bridge = get_bridge()?;
    match parsed.target {
        SendTarget::Session(session_id) => {
            bridge.send_message(&session_id, parsed.text.as_ref(), parsed.notify_when_idle).await
        }
        SendTarget::Reference(reference) => {
            bridge.send_reference(&reference, parsed.text.as_ref(), parsed.notify_when_idle).await
        }
    }
}
