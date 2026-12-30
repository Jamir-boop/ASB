//! The strict checks of the bodies that the relay, the members, and the ASB Bridge send, and the reasons that they can have.

use asb_core::claude::registry::is_phone_name;
use asb_core::js::{Lossless, Units};
use asb_core::machine_group::{object, text, text_of};
use asb_core::references::{Reference, is_uuid, parse_reference, valid_machine_id};

use crate::http::ClientReply;

const REASONS: [&str; 5] = ["machine-offline", "target-unavailable", "too-large", "rate-limited", "refused"];
const STATUSES: [&str; 6] = ["held", "denied", "expired", "delivered", "refused", "dropped"];
const MAX_HOPS: usize = 32;
const MAX_IDS: usize = 256;
const MAX_NAME: usize = 128;
const MAX_TEXT: usize = 1_048_576;
/// The longest `remainingMs` of an exact deliver.
const MAX_REMAINING_MS: f64 = 10_000.0;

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

/// `exactKeys` of `local_http`, for a body that stays lossless.
pub(super) fn has_keys(value: &Lossless, required: &[&str], optional: &[&str]) -> bool {
    let Lossless::Object(entries) = value else { return false };
    let is_known = |key: &Units| required.iter().chain(optional).any(|name| Units::from(*name) == *key);
    required.iter().all(|key| value.get(key).is_some()) && entries.keys().all(is_known)
}

fn is_text(value: Option<&Lossless>, min: usize, max: usize) -> bool {
    matches!(value, Some(Lossless::String(text)) if (min..=max).contains(&text.len()))
}

fn is_optional_text(value: Option<&Lossless>, max: usize) -> bool {
    value.is_none() || is_text(value, 0, max)
}

fn is_one_of(value: Option<&Lossless>, texts: &[&str]) -> bool {
    text_of(value).is_some_and(|text| texts.contains(&&*text))
}

fn is_uuid_value(value: Option<&Lossless>) -> bool {
    text_of(value).is_some_and(|text| is_uuid(&text))
}

fn is_machine_id(value: Option<&Lossless>) -> bool {
    text_of(value).is_some_and(|text| valid_machine_id(&text))
}

/// `api: 2`
fn is_second_api(value: &Lossless) -> bool {
    value.get("api") == Some(&Lossless::Number(2.0))
}

/// C0, DEL, and C1.
pub(super) fn is_control(unit: u16) -> bool {
    matches!(unit, 0..=0x1f | 0x7f..=0x9f)
}

fn valid_sender(sender: Option<&Lossless>) -> bool {
    let Some(sender) = sender else { return false };
    let is_name = |name: &Units| {
        (1..=MAX_NAME).contains(&name.len())
            && !name.as_slice().iter().copied().any(is_control)
            && !is_phone_name(&name.trim().to_string_lossy())
    };
    has_keys(sender, &["machineId", "sessionId", "name", "mode", "agent"], &[])
        && is_machine_id(sender.get("machineId"))
        && is_uuid_value(sender.get("sessionId"))
        && matches!(sender.get("name"), Some(Lossless::String(name)) if is_name(name))
        && is_one_of(sender.get("mode"), &["prompting", "bypass", "unknown"])
        && is_one_of(sender.get("agent"), &["claude", "codex"])
}

fn valid_message(message: Option<&Lossless>) -> bool {
    let Some(message) = message else { return false };
    let is_hop = |hop: &Lossless| {
        text_of(Some(hop))
            .is_some_and(|hop| hop.len() == 24 && hop.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    };
    has_keys(message, &["msgId", "text", "hopChain"], &[])
        && is_uuid_value(message.get("msgId"))
        && is_text(message.get("text"), 1, MAX_TEXT)
        && matches!(message.get("hopChain"), Some(Lossless::Array(hops)) if hops.len() <= MAX_HOPS && hops.iter().all(is_hop))
}

/// The v1 receipt control: it carries no text and names no destination.
fn valid_control(control: Option<&Lossless>) -> bool {
    let Some(control) = control else { return false };
    let are_ids = |ids: &Lossless| matches!(ids, Lossless::Array(ids) if ids.len() <= MAX_IDS && ids.iter().all(|id| is_uuid_value(Some(id))));
    let optional = ["status_detail", "reason", "drop_reason", "dropped_msg_ids"];
    has_keys(control, &["action", "orig_msg_id", "status"], &optional)
        && is_one_of(control.get("action"), &["peer_message_status"])
        && is_uuid_value(control.get("orig_msg_id"))
        && is_one_of(control.get("status"), &STATUSES)
        && is_optional_text(control.get("status_detail"), 64)
        && is_optional_text(control.get("reason"), 1000)
        && is_optional_text(control.get("drop_reason"), 64)
        && control.get("dropped_msg_ids").is_none_or(are_ids)
}

/// Plan 9.7: the body of `POST /peer/v1/deliver`, and with `with_machine` the one of `POST /api/relay/send` with the target `machineId`.
pub fn valid_relay_body(value: &Lossless, with_machine: bool) -> bool {
    let is_message = value.get("message").is_some();
    let kind = if is_message { "message" } else { "control" };
    let keys = ["targetSessionId", "sender", kind, "machineId"];
    has_keys(value, if with_machine { &keys } else { &keys[..3] }, &[])
        && (!with_machine || is_machine_id(value.get("machineId")))
        && is_uuid_value(value.get("targetSessionId"))
        && valid_sender(value.get("sender"))
        && if is_message { valid_message(value.get(kind)) } else { valid_control(value.get(kind)) }
}

/// The full reference of a `target` on this machine.
pub(super) fn target_reference(target: Option<&Lossless>, machine_id: &str) -> Option<Reference> {
    let target = target.filter(|target| has_keys(target, &["sourceId", "scopeTag", "type", "appId"], &[]))?;
    let field = |name| text_of(target.get(name));
    let (source_id, scope_tag) = (field("sourceId")?, field("scopeTag")?);
    let (kind, app_id) = (field("type")?, field("appId")?);
    // The parser checks every field, so a field cannot add a segment or hide another one.
    parse_reference(&format!("asb:1/{machine_id}/{source_id}/{scope_tag}/{kind}:{app_id}")).ok()
}

pub fn valid_resolve_request(value: &Lossless, machine_id: &str) -> bool {
    has_keys(value, &["api", "target"], &[])
        && is_second_api(value)
        && target_reference(value.get("target"), machine_id).is_some()
}

/// The reply of a member to a resolve: `Err` is why it cannot send to this session now. `None` is not a valid reply.
pub fn resolve_reply(value: &Lossless) -> Option<Result<(), &'static str>> {
    if !is_second_api(value) {
        return None;
    }
    if has_keys(value, &["api", "outcome"], &[]) && is_one_of(value.get("outcome"), &["ready"]) {
        return Some(Ok(()));
    }
    let is_refusal =
        has_keys(value, &["api", "outcome", "reason"], &[]) && is_one_of(value.get("outcome"), &["unavailable"]);
    if is_refusal { exact_reason(value.get("reason")).map(Err) } else { None }
}

pub fn valid_deliver_request(value: &Lossless, machine_id: &str) -> bool {
    has_keys(value, &["api", "target", "sender", "message", "remainingMs"], &[])
        && is_second_api(value)
        && target_reference(value.get("target"), machine_id).is_some()
        && valid_sender(value.get("sender"))
        && valid_message(value.get("message"))
        && remaining_ms(value).is_some()
}

/// `remainingMs` when it is an integer in its limits.
pub(super) fn remaining_ms(value: &Lossless) -> Option<i64> {
    match value.get("remainingMs") {
        Some(Lossless::Number(ms)) if ms.fract() == 0.0 && (0.0..=MAX_REMAINING_MS).contains(ms) => Some(*ms as i64),
        _ => None,
    }
}

fn exact_reason(value: Option<&Lossless>) -> Option<&'static str> {
    text_of(value).and_then(|text| known_reason(&text))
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

    /// `outcome`, and `reason` when there is one.
    pub(super) fn fields(self) -> impl Iterator<Item = (&'static str, Lossless)> {
        let reason = self.reason().map(|reason| ("reason", text(reason)));
        std::iter::once(("outcome", text(self.name()))).chain(reason)
    }

    /// `validOutcome`
    fn read(value: &Lossless, extra: &[&str]) -> Option<Self> {
        let is_plain = has_keys(value, &[extra, &["outcome"]].concat(), &[]);
        let has_reason = has_keys(value, &[extra, &["outcome", "reason"]].concat(), &[]);
        match &*text_of(value.get("outcome"))? {
            "submitted" if is_plain => Some(Self::Submitted),
            "unknown" if is_plain => Some(Self::Unknown),
            "not-sent" if has_reason => exact_reason(value.get("reason")).map(Self::NotSent),
            _ => None,
        }
    }
}

/// The reply of a member to an exact deliver, with its message ID (`validDeliverReply`).
pub fn deliver_reply(value: &Lossless) -> Option<(Outcome, String)> {
    let outcome = Outcome::read(value, &["api", "msgId"]).filter(|_| is_second_api(value))?;
    let message_id = text_of(value.get("msgId")).filter(|id| is_uuid(id))?;
    Some((outcome, message_id))
}

/// The reply of the relay to `POST /deliver-bound` (`validBoundReply`).
pub fn bound_reply(value: &Lossless) -> Option<Outcome> {
    Outcome::read(value, &[])
}

/// The receipt of an exact member send: the body of the call `/api/relay/receipt` of the relay.
pub fn valid_receipt_body(value: &Lossless) -> bool {
    has_keys(value, &["machineId", "control"], &[])
        && is_machine_id(value.get("machineId"))
        && valid_control(value.get("control"))
}

/// The control variant of `POST /peer/v2/deliver`.
pub fn valid_receipt_request(value: &Lossless) -> bool {
    has_keys(value, &["api", "control"], &[]) && is_second_api(value) && valid_control(value.get("control"))
}

pub fn valid_relay_reply(value: &Lossless) -> bool {
    let is_ok = |ok| value.get("ok") == Some(&Lossless::Bool(ok));
    (has_keys(value, &["ok", "outcome"], &[]) && is_ok(true) && is_one_of(value.get("outcome"), &["socket-written"]))
        || (has_keys(value, &["ok", "reason"], &[]) && is_ok(false) && is_one_of(value.get("reason"), &REASONS))
}

/// The `applied` count of an outbox.
pub(super) fn applied_count(value: &Lossless) -> Option<f64> {
    match value.get("applied") {
        Some(Lossless::Number(count)) if has_keys(value, &["applied"], &[]) => {
            (count.fract() == 0.0 && *count >= 0.0).then_some(*count)
        }
        _ => None,
    }
}

/// `{ ok: false, reason }` of a v1 deliver.
pub(super) fn refused(reason: &str) -> Lossless {
    object([("ok", Lossless::Bool(false)), ("reason", text(reason))])
}

/// Plan 8.4: what a member's reply to `POST /peer/v1/deliver` proves. `unknown` goes only to the local bridge, never on the member wire.
/// A v1 member also sends `target-unavailable`, `refused`, and `machine-offline` when it is not sure, so these are unknown.
pub fn member_outcome(reply: ClientReply) -> Lossless {
    if matches!(reply.status, 400 | 401 | 403 | 410) {
        return refused("refused");
    }
    let is_proved = |body: &Lossless| {
        body.get("ok") == Some(&Lossless::Bool(true)) || is_one_of(body.get("reason"), &["too-large", "rate-limited"])
    };
    if reply.status == 200 && valid_relay_reply(&reply.body) && is_proved(&reply.body) {
        return reply.body;
    }
    refused("unknown")
}

/// A session of the peer list of a member.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub session_id: String,
    pub name: Units,
    /// `claude` or `codex`.
    pub agent: String,
    pub status: Units,
    pub remote_control: bool,
}

impl Peer {
    fn read(value: &Lossless) -> Option<Self> {
        let is_valid = has_keys(value, &["sessionId", "name", "agent", "status", "remoteControl"], &[])
            && is_uuid_value(value.get("sessionId"))
            && is_text(value.get("name"), 1, MAX_NAME)
            && is_one_of(value.get("agent"), &["claude", "codex"])
            && is_text(value.get("status"), 0, 32);
        let units = |name| if let Some(Lossless::String(text)) = value.get(name) { Some(text.clone()) } else { None };
        let Some(Lossless::Bool(remote_control)) = value.get("remoteControl").filter(|_| is_valid) else { return None };
        Some(Self {
            session_id: text_of(value.get("sessionId"))?,
            name: units("name")?,
            agent: text_of(value.get("agent"))?,
            status: units("status")?,
            remote_control: *remote_control,
        })
    }

    pub(super) fn fields(&self) -> [(&'static str, Lossless); 5] {
        [
            ("sessionId", text(&self.session_id)),
            ("name", self.name.clone().into()),
            ("agent", text(&self.agent)),
            ("status", self.status.clone().into()),
            ("remoteControl", Lossless::Bool(self.remote_control)),
        ]
    }
}

/// Plan 16.6: a member's `/peer/v1/peers` reply; invalid entries are dropped, and more than 256 entries are no list.
pub fn peer_list(value: &Lossless) -> Option<Vec<Peer>> {
    match value.get("peers") {
        Some(Lossless::Array(peers)) if has_keys(value, &["peers"], &[]) && peers.len() <= MAX_IDS => {
            Some(peers.iter().filter_map(Peer::read).collect())
        }
        _ => None,
    }
}
