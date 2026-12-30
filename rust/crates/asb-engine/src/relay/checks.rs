//! The strict checks of the bodies that the relay, the members, and the ASB Bridge send, and the reasons that they can have.

use asb_core::claude::registry::is_phone_name;
use asb_core::js;
use asb_core::local_http::exact_keys;
use asb_core::references::{Reference, is_uuid, parse_reference, valid_machine_id};
use serde_json::{Value, json};

use crate::http::ClientReply;

const REASONS: [&str; 5] = ["machine-offline", "target-unavailable", "too-large", "rate-limited", "refused"];
const STATUSES: [&str; 6] = ["held", "denied", "expired", "delivered", "refused", "dropped"];
const MAX_HOPS: usize = 32;
const MAX_IDS: usize = 256;
const MAX_NAME: usize = 128;
const MAX_TEXT: usize = 1_048_576;
/// The longest `remainingMs` of an exact deliver.
const MAX_REMAINING_MS: i64 = 10_000;

/// The exact member routes (`SYSTEM_OVERVIEW.md`, "Exact member sends"). The one reason enum of both v2 replies.
pub const EXACT_REASONS: [&str; 23] = [
    "invalid-reference",
    "unsupported-reference-version",
    "no-machine-identity",
    "unknown-machine",
    "stale-source",
    "stale-source-scope",
    "ambiguous-identity",
    "ambiguous-compact-reference",
    "unsupported-platform",
    "unsupported-type",
    "source-disabled",
    "not-found",
    "ambiguous-source",
    "native-scope-unavailable",
    "native-unavailable",
    "not-live",
    "not-mapped",
    "target-unavailable",
    "relay-unavailable",
    "binding-expired",
    "target-changed",
    "too-large",
    "rate-limited",
];

/// The length is in UTF-16 units.
fn is_text(value: &Value, min: usize, max: usize) -> bool {
    value.as_str().is_some_and(|text| (min..=max).contains(&js::utf16_len(text)))
}

fn is_one_of(value: &Value, texts: &[&str]) -> bool {
    value.as_str().is_some_and(|text| texts.contains(&text))
}

fn is_uuid_value(value: &Value) -> bool {
    value.as_str().is_some_and(is_uuid)
}

fn is_machine_id(value: &Value) -> bool {
    value.as_str().is_some_and(valid_machine_id)
}

fn valid_sender(sender: &Value) -> bool {
    let is_name = |name: &str| !name.contains(char::is_control) && !is_phone_name(js::trim(name));
    exact_keys(sender, &["machineId", "sessionId", "name", "mode", "agent"], &[])
        && is_machine_id(&sender["machineId"])
        && is_uuid_value(&sender["sessionId"])
        && is_text(&sender["name"], 1, MAX_NAME)
        && sender["name"].as_str().is_some_and(is_name)
        && is_one_of(&sender["mode"], &["prompting", "bypass", "unknown"])
        && is_one_of(&sender["agent"], &["claude", "codex"])
}

fn valid_message(message: &Value) -> bool {
    let is_hop = |hop: &Value| {
        hop.as_str()
            .is_some_and(|hop| hop.len() == 24 && hop.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    };
    exact_keys(message, &["msgId", "text", "hopChain"], &[])
        && is_uuid_value(&message["msgId"])
        && is_text(&message["text"], 1, MAX_TEXT)
        && message["hopChain"].as_array().is_some_and(|hops| hops.len() <= MAX_HOPS && hops.iter().all(is_hop))
}

/// The v1 receipt control: it carries no text and names no destination.
fn valid_control(control: &Value) -> bool {
    let is_short = |name: &str, max| control.get(name).is_none_or(|text| is_text(text, 0, max));
    let are_ids = |ids: &Value| ids.as_array().is_some_and(|ids| ids.len() <= MAX_IDS && ids.iter().all(is_uuid_value));
    let optional = ["status_detail", "reason", "drop_reason", "dropped_msg_ids"];
    exact_keys(control, &["action", "orig_msg_id", "status"], &optional)
        && control["action"] == "peer_message_status"
        && is_uuid_value(&control["orig_msg_id"])
        && is_one_of(&control["status"], &STATUSES)
        && is_short("status_detail", 64)
        && is_short("reason", 1000)
        && is_short("drop_reason", 64)
        && control.get("dropped_msg_ids").is_none_or(are_ids)
}

/// Plan 9.7: the body of `POST /peer/v1/deliver`, and with `with_machine` the one of `POST /api/relay/send` with the target `machineId`.
pub fn valid_relay_body(value: &Value, with_machine: bool) -> bool {
    let is_message = value.get("message").is_some();
    let kind = if is_message { "message" } else { "control" };
    let keys = ["targetSessionId", "sender", kind, "machineId"];
    exact_keys(value, if with_machine { &keys } else { &keys[..3] }, &[])
        && (!with_machine || is_machine_id(&value["machineId"]))
        && is_uuid_value(&value["targetSessionId"])
        && valid_sender(&value["sender"])
        && if is_message { valid_message(&value[kind]) } else { valid_control(&value[kind]) }
}

/// The full reference of a `target` on this machine.
pub(super) fn target_reference(target: &Value, machine_id: &str) -> Option<Reference> {
    if !exact_keys(target, &["sourceId", "scopeTag", "type", "appId"], &[]) {
        return None;
    }
    let (source_id, scope_tag) = (target["sourceId"].as_str()?, target["scopeTag"].as_str()?);
    let (kind, app_id) = (target["type"].as_str()?, target["appId"].as_str()?);
    // The parser checks every field, so a field cannot add a segment or hide another one.
    parse_reference(&format!("asb:1/{machine_id}/{source_id}/{scope_tag}/{kind}:{app_id}")).ok()
}

pub fn valid_resolve_request(value: &Value, machine_id: &str) -> bool {
    exact_keys(value, &["api", "target"], &[])
        && value["api"] == 2
        && target_reference(&value["target"], machine_id).is_some()
}

/// The reply of a member to a resolve: `Err` is why it cannot send to this session now. `None` is not a valid reply.
pub fn resolve_reply(value: &Value) -> Option<Result<(), &'static str>> {
    if value["api"] != 2 {
        return None;
    }
    if exact_keys(value, &["api", "outcome"], &[]) && value["outcome"] == "ready" {
        return Some(Ok(()));
    }
    let is_refusal = exact_keys(value, &["api", "outcome", "reason"], &[]) && value["outcome"] == "unavailable";
    if is_refusal { known_reason(value["reason"].as_str()?).map(Err) } else { None }
}

pub fn valid_deliver_request(value: &Value, machine_id: &str) -> bool {
    exact_keys(value, &["api", "target", "sender", "message", "remainingMs"], &[])
        && value["api"] == 2
        && target_reference(&value["target"], machine_id).is_some()
        && valid_sender(&value["sender"])
        && valid_message(&value["message"])
        && remaining_ms(value).is_some()
}

/// `remainingMs` when it is an integer in its limits.
pub(super) fn remaining_ms(value: &Value) -> Option<i64> {
    value["remainingMs"].as_i64().filter(|ms| (0..=MAX_REMAINING_MS).contains(ms))
}

/// The reason when both v2 replies can have it.
pub(super) fn known_reason(reason: &str) -> Option<&'static str> {
    EXACT_REASONS.into_iter().find(|known| *known == reason)
}

/// What is proved about one exact send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Submitted,
    /// It can be written or not.
    Unknown,
    /// Nothing was written.
    NotSent(&'static str),
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Self::Submitted => "submitted",
            Self::Unknown => "unknown",
            Self::NotSent(_) => "not-sent",
        }
    }

    pub fn reason(self) -> Option<&'static str> {
        if let Self::NotSent(reason) = self { Some(reason) } else { None }
    }

    /// `validOutcome`
    fn read(value: &Value, extra: &[&str]) -> Option<Self> {
        let is_plain = exact_keys(value, &[extra, &["outcome"]].concat(), &[]);
        let has_reason = exact_keys(value, &[extra, &["outcome", "reason"]].concat(), &[]);
        match value["outcome"].as_str()? {
            "submitted" if is_plain => Some(Self::Submitted),
            "unknown" if is_plain => Some(Self::Unknown),
            "not-sent" if has_reason => known_reason(value["reason"].as_str()?).map(Self::NotSent),
            _ => None,
        }
    }
}

/// The reply of a member to an exact deliver, with its message ID (`validDeliverReply`).
pub fn deliver_reply(value: &Value) -> Option<(Outcome, &str)> {
    let outcome = Outcome::read(value, &["api", "msgId"]).filter(|_| value["api"] == 2)?;
    let message_id = value["msgId"].as_str().filter(|id| is_uuid(id))?;
    Some((outcome, message_id))
}

/// The reply of the relay to `POST /deliver-bound` (`validBoundReply`).
pub fn bound_reply(value: &Value) -> Option<Outcome> {
    Outcome::read(value, &[])
}

/// The receipt of an exact member send: the body of the call `/api/relay/receipt` of the relay.
pub fn valid_receipt_body(value: &Value) -> bool {
    exact_keys(value, &["machineId", "control"], &[])
        && is_machine_id(&value["machineId"])
        && valid_control(&value["control"])
}

/// The control variant of `POST /peer/v2/deliver`.
pub fn valid_receipt_request(value: &Value) -> bool {
    exact_keys(value, &["api", "control"], &[]) && value["api"] == 2 && valid_control(&value["control"])
}

pub fn valid_relay_reply(value: &Value) -> bool {
    (exact_keys(value, &["ok", "outcome"], &[]) && value["ok"] == true && value["outcome"] == "socket-written")
        || (exact_keys(value, &["ok", "reason"], &[]) && value["ok"] == false && is_one_of(&value["reason"], &REASONS))
}

/// The `applied` count of an outbox.
pub(super) fn applied_count(value: &Value) -> Option<u64> {
    value["applied"].as_u64().filter(|_| exact_keys(value, &["applied"], &[]))
}

/// `{ ok: false, reason }` of a v1 deliver.
pub(super) fn refused(reason: &str) -> Value {
    json!({ "ok": false, "reason": reason })
}

/// Plan 8.4: what a member's reply to `POST /peer/v1/deliver` proves. `unknown` goes only to the local bridge, never on the member wire.
/// A v1 member also sends `target-unavailable`, `refused`, and `machine-offline` when it is not sure, so these are unknown.
pub fn member_outcome(reply: ClientReply) -> Value {
    if matches!(reply.status, 400 | 401 | 403 | 410) {
        return refused("refused");
    }
    let is_proved = |body: &Value| body["ok"] == true || is_one_of(&body["reason"], &["too-large", "rate-limited"]);
    if reply.status == 200 && valid_relay_reply(&reply.body) && is_proved(&reply.body) {
        return reply.body;
    }
    refused("unknown")
}

/// A session of the peer list of a member.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub session_id: String,
    pub name: String,
    /// `claude` or `codex`.
    pub agent: String,
    pub status: String,
    pub remote_control: bool,
}

impl Peer {
    fn read(value: &Value) -> Option<Self> {
        let is_valid = exact_keys(value, &["sessionId", "name", "agent", "status", "remoteControl"], &[])
            && is_uuid_value(&value["sessionId"])
            && is_text(&value["name"], 1, MAX_NAME)
            && is_one_of(&value["agent"], &["claude", "codex"])
            && is_text(&value["status"], 0, 32);
        let text = |name: &str| value[name].as_str().filter(|_| is_valid).map(str::to_owned);
        Some(Self {
            session_id: text("sessionId")?,
            name: text("name")?,
            agent: text("agent")?,
            status: text("status")?,
            remote_control: value["remoteControl"].as_bool()?,
        })
    }

    pub(super) fn to_json(&self) -> Value {
        json!({ "sessionId": self.session_id, "name": self.name, "agent": self.agent, "status": self.status,
            "remoteControl": self.remote_control })
    }
}

/// Plan 16.6: a member's `/peer/v1/peers` reply; invalid entries are dropped, and more than 256 entries are no list.
pub fn peer_list(value: &Value) -> Option<Vec<Peer>> {
    let peers =
        value["peers"].as_array().filter(|peers| exact_keys(value, &["peers"], &[]) && peers.len() <= MAX_IDS)?;
    Some(peers.iter().filter_map(Peer::read).collect())
}
