//! The handlers of the member routes and the loopback routes of the relay, and the sending side of a message to a member. The wire replies and the
//! order of their checks are the contract with the other machines and with the ASB Bridge.

use std::rc::Rc;
use std::time::Duration;

use asb_core::js::{Lossless, Units};
use asb_core::machine_group::{machine_id_of, object, text, text_of};
use asb_core::process::random_uuid;
use asb_core::references::is_uuid;
use asb_core::sources::AppSource;
use serde_json::json;
use tokio::time::sleep;

use super::checks::{
    Outcome, applied_count, bound_reply, deliver_reply, has_keys, is_control, known_reason, member_outcome, peer_list,
    refused, remaining_ms, resolve_reply, target_reference, valid_deliver_request, valid_receipt_body,
    valid_receipt_request, valid_relay_body, valid_relay_reply, valid_resolve_request,
};
use super::homes::{RelayHome, relay_homes};
use super::outbox::OutboxError;
use super::supervisor::{BindRequest, RELAY_DELIVER_MS, RelayError, RelaySupervisor, Wake};
use crate::HttpError;
use crate::gateway::{OptionalRoute, PeerReply};
use crate::group::{GroupTls, PeerCall, PollerState, RelayRoutes, Reply};
use crate::http::{ClientError, ClientReply};
use crate::ordered::OrderedMap;
use crate::targets::{Binding, Identity, ReturnTarget};
use crate::tasks::{blocking, run_to_end};
use crate::usage::LocalFuture;

/// The sender waits this time for the member. `RELAY_DELIVER_MS` has the other limits of the nest.
const MEMBER_POST_MS: i64 = 10_000;
/// The relay write to the target (5 s) and its 150 ms flush must end this long before the member deadline.
const RELAY_WRITE_MS: i64 = 5_500;
/// Exact member receipts: the life of a send attempt, the attempts kept, the controls of one attempt, and the time limits.
const ATTEMPT_MS: i64 = 30 * 60_000;
const ATTEMPTS: usize = 1024;
const CONTROLS_PER_ATTEMPT: u32 = 4;
const RECEIPT_POST_MS: i64 = 4_000;
const OUTBOX_MS: i64 = 2_000;
/// The on-demand proxy rows of `asb agent open-session` for a member session that can wake: each ends 30 min after its last use,
/// and one member has at most 64 (a new one ends the least recently used).
const ON_DEMAND_MS: i64 = 30 * 60_000;
const ON_DEMAND_PER_MEMBER: usize = 64;
/// The v1 reasons that a relay send of an on-demand row keeps; another proved not-sent reason is `refused`.
const ON_DEMAND_REASONS: [&str; 3] = ["too-large", "rate-limited", "machine-offline"];
/// A send to an on-demand row ends inside the 30 s engine call of the relay. A `binding-expired` answer (the member woke the session too
/// late for the write) gets one more try after 1 s, when the resolve (4 s) and a deliver that leaves the member its relay write still fit.
const ON_DEMAND_SEND_MS: i64 = 28_000;
const ON_DEMAND_RETRY_WAIT_MS: i64 = 1_000;
const RESOLVE_MS: i64 = 4_000;
/// The member gets `remainingMs` - 1000 and keeps 500 ms of it, so a deliver of 7 s or less leaves it no time for the 5.5 s write.
const SHORTEST_WRITE_DELIVER_MS: i64 = RELAY_WRITE_MS + 1_500;
const MAX_SHOWN_NAME: isize = 128;

/// A session of a member that `asb agent open-session` opened here.
#[derive(Clone)]
pub(super) struct OnDemandRow {
    identity: Identity,
    session_id: String,
    /// The native keys of the member row.
    session_ids: Vec<String>,
    name: Units,
    used_at_ms: i64,
}

/// Where the receipts of an exact send go.
enum ReceiptPath {
    /// The outbox of the receiver of the sending task.
    Outbox(ReturnTarget),
    /// A native Claude sender of an on-demand row: the local relay writes the receipt from that proxy row, as for a v1 receipt.
    Relay { row: OnDemandRow, sender_session_id: String },
}

impl ReceiptPath {
    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Outbox(one), Self::Outbox(other)) => {
                one.runtime_session_id == other.runtime_session_id
                    && one.pid == other.pid
                    && one.proc_start == other.proc_start
                    && one.messaging_socket_path == other.messaging_socket_path
            }
            (Self::Relay { sender_session_id: one, .. }, Self::Relay { sender_session_id: other, .. }) => one == other,
            _ => false,
        }
    }
}

/// An exact member send of this engine, in memory only (no text): the receipts of the member come back to it.
pub(super) struct Attempt {
    fingerprint: String,
    reference: String,
    path: Rc<ReceiptPath>,
    expires_at_ms: i64,
    controls: u32,
}

/// By message ID, the oldest first.
#[derive(Default)]
pub(super) struct Attempts(OrderedMap<String, Attempt>);

impl Attempts {
    fn live(&mut self, message_id: &str, fingerprint: &str, now: i64) -> Option<&mut Attempt> {
        self.0.get_mut(message_id).filter(|attempt| now < attempt.expires_at_ms && attempt.fingerprint == fingerprint)
    }

    fn insert(&mut self, message_id: &str, attempt: Attempt) {
        // Two equal sends at one time both go out, as in 1.26.0: the later one takes the place of the other.
        match self.0.get_mut(message_id) {
            Some(place) => *place = attempt,
            None => drop(self.0.get_or_insert_with(message_id.to_owned(), || attempt)),
        }
        while self.0.len() > ATTEMPTS {
            let oldest = self.0.ordered().first().map(|(id, _)| (*id).clone());
            self.0.remove(&oldest.unwrap_or_default());
        }
    }
}

/// `asb agent open-session` of a session on a member.
#[derive(Clone, Debug)]
pub struct OnDemandSession {
    pub identity: Identity,
    /// The native keys of the member row; the proxy row takes the first UUID.
    pub session_ids: Vec<String>,
    pub name: Units,
}

/// One message to one session of a member.
#[derive(Clone, Debug)]
pub struct ExactSend {
    pub identity: Identity,
    /// `{ sessionId, name, mode, agent }`
    pub sender: Lossless,
    /// `{ msgId, text, hopChain }`
    pub message: Lossless,
    pub remaining_ms: i64,
    /// The receipts of the member go to the outbox of the receiver of the sending task.
    pub return_to: ReturnTarget,
    /// The reference that the task gave, when it is not the full one.
    pub receipt_reference: Option<String>,
}

fn answer(body: Lossless) -> PeerReply {
    PeerReply { status: 200, body }
}

fn invalid() -> PeerReply {
    PeerReply::new(400, json!({ "error": "Invalid relay request." }))
}

fn wrong_machine() -> PeerReply {
    PeerReply::new(403, json!({ "error": "The sender machine does not match." }))
}

/// The value of a body with these valid keys.
fn field(value: &Lossless, name: &str) -> Lossless {
    value.get(name).cloned().unwrap_or(Lossless::Null)
}

fn sender_machine(value: &Lossless) -> String {
    text_of(value.get("sender").and_then(|sender| sender.get("machineId"))).unwrap_or_default()
}

/// The object without this key.
fn without(value: Lossless, name: &str) -> Lossless {
    match value {
        Lossless::Object(mut entries) => {
            entries.shift_remove(&Units::from(name));
            Lossless::Object(entries)
        }
        value => value,
    }
}

/// `{ api: 2, msgId, outcome, reason? }`
fn exact_answer(message_id: &str, outcome: Outcome) -> PeerReply {
    let start = [("api", Lossless::Number(2.0)), ("msgId", text(message_id))];
    answer(object(start.into_iter().chain(outcome.fields())))
}

fn sent(sent: bool) -> PeerReply {
    answer(object([("sent", Lossless::Bool(sent))]))
}

fn target_of(identity: &Identity) -> Lossless {
    object([
        ("sourceId", text(&identity.source_id)),
        ("scopeTag", text(&identity.scope_tag)),
        ("type", text(identity.kind.name())),
        ("appId", text(&identity.app_id)),
    ])
}

fn millis(ms: i64) -> Duration {
    Duration::from_millis(ms.max(0).unsigned_abs())
}

impl RelaySupervisor {
    /// `GET /peer/v1/peers`: an empty list also for a relay that does not run or answer.
    pub fn peer_peers(&self) -> LocalFuture<PeerReply> {
        let relay = self.clone();
        run_to_end(async move {
            let reply = relay.relay_request("/peers", None, None).await;
            let peers = reply.ok().and_then(|reply| peer_list(&reply)).unwrap_or_default();
            answer(object([("peers", Lossless::Array(peers.iter().map(|peer| object(peer.fields())).collect()))]))
        })
    }

    /// `POST /peer/v1/deliver`; `caller` is the fingerprint of the member certificate.
    pub fn peer_deliver(&self, value: Lossless, caller: &str) -> LocalFuture<PeerReply> {
        let (relay, caller) = (self.clone(), machine_id_of(caller).to_owned());
        run_to_end(async move {
            if !valid_relay_body(&value, false) {
                return invalid();
            }
            if sender_machine(&value) != caller {
                return wrong_machine();
            }
            let reply = relay.relay_request("/deliver", Some(&value), None).await;
            answer(reply.ok().filter(valid_relay_reply).unwrap_or_else(|| refused("target-unavailable")))
        })
    }

    async fn bind(&self, value: &Lossless, request: BindRequest) -> Result<Binding, &'static str> {
        let reference = target_reference(value.get("target"), &self.options().group.self_id());
        let reference = reference.ok_or("target-unavailable")?.to_string();
        let bound = self.options().binder.bind(BindRequest { reference, ..request }).await;
        bound.map_err(|code| known_reason(code).unwrap_or("target-unavailable"))
    }

    /// `POST /peer/v2/resolve-session`: read-only, the member says if it can send to this one session now.
    pub fn peer_resolve_exact(&self, value: Lossless) -> LocalFuture<PeerReply> {
        let relay = self.clone();
        run_to_end(async move {
            if !valid_resolve_request(&value, &relay.options().group.self_id()) {
                return invalid();
            }
            let request = BindRequest {
                reference: String::new(),
                message_id: random_uuid(),
                remaining_ms: 0,
                wake: Wake::IfPossible,
            };
            let reason = match relay.bind(&value, request).await {
                Err(reason) => Some(reason),
                Ok(_) if !relay.is_running() => Some("relay-unavailable"),
                Ok(_) => None,
            };
            let outcome = if reason.is_some() { "unavailable" } else { "ready" };
            let start = [("api", Lossless::Number(2.0)), ("outcome", text(outcome))];
            answer(object(start.into_iter().chain(reason.map(|reason| ("reason", text(reason))))))
        })
    }

    /// `POST /peer/v2/deliver`: one bound write through the relay, inside the sender's deadline, or (with exactly `api` and
    /// `control`) the receipt of an exact send of this engine.
    pub fn peer_deliver_exact(&self, value: Lossless, caller: &str) -> LocalFuture<PeerReply> {
        let (relay, caller) = (self.clone(), caller.to_owned());
        run_to_end(async move {
            if has_keys(&value, &["api", "control"], &[]) {
                return relay.peer_receipt(&value, &caller).await;
            }
            let remaining = remaining_ms(&value);
            let is_valid = valid_deliver_request(&value, &relay.options().group.self_id());
            let Some(remaining) = remaining.filter(|_| is_valid) else { return invalid() };
            if sender_machine(&value) != machine_id_of(&caller) {
                return wrong_machine();
            }
            let message_id = text_of(value.get("message").and_then(|message| message.get("msgId"))).unwrap_or_default();
            exact_answer(&message_id, relay.deliver_bound_member(&value, &message_id, remaining).await)
        })
    }

    async fn deliver_bound_member(&self, value: &Lossless, message_id: &str, remaining: i64) -> Outcome {
        let bind_at_ms = self.now();
        let deadline = bind_at_ms + (remaining - 500).min(RELAY_DELIVER_MS);
        let request = BindRequest {
            reference: String::new(),
            message_id: message_id.to_owned(),
            remaining_ms: (deadline - bind_at_ms).max(0),
            // The engine can wake a closed Desktop session only in the time before the relay write.
            wake: Wake::WithinMs((deadline - RELAY_WRITE_MS - bind_at_ms).max(0)),
        };
        let binding = match self.bind(value, request).await {
            Ok(binding) => binding,
            Err(reason) => return Outcome::NotSent(reason),
        };
        // The relay write (5 s and the 150 ms flush) must end before the member deadline.
        let expires_at_ms = binding.expires_at_ms.min((deadline - RELAY_WRITE_MS) as f64);
        if expires_at_ms <= self.now() as f64 {
            return Outcome::NotSent("binding-expired");
        }
        if !self.is_running() {
            return Outcome::NotSent("relay-unavailable");
        }
        let body = object([
            ("binding", binding_json(&Binding { expires_at_ms, ..binding })),
            ("sender", field(value, "sender")),
            ("message", field(value, "message")),
        ]);
        match self.relay_request("/deliver-bound", Some(&body), Some(deadline - self.now())).await {
            Ok(reply) => bound_reply(&reply).unwrap_or(Outcome::Unknown),
            Err(error) if error.is_refusal() => Outcome::NotSent("relay-unavailable"),
            Err(_) => Outcome::Unknown,
        }
    }

    /// The control variant of `POST /peer/v2/deliver`: the receipt of the member for an exact send of this engine. Every failed
    /// check gives the same reply, so the route does not show which message IDs exist.
    async fn peer_receipt(&self, value: &Lossless, caller: &str) -> PeerReply {
        if !valid_receipt_request(value) {
            return invalid();
        }
        let control = field(value, "control");
        let message_id = text_of(control.get("orig_msg_id")).unwrap_or_default();
        exact_answer(&message_id, self.write_member_receipt(&control, &message_id, caller).await)
    }

    async fn write_member_receipt(&self, control: &Lossless, message_id: &str, caller: &str) -> Outcome {
        let status = field(control, "status");
        let is_dropped = status == text("dropped");
        let found = self.attempt_of_receipt(control, message_id, caller, is_dropped);
        let Some((path, reference, message_ids)) = found else { return Outcome::NotSent("binding-expired") };
        let message_ids = Lossless::Array(message_ids.iter().map(|id| text(id)).collect());
        let fields = ["status_detail", "reason", "drop_reason"]
            .into_iter()
            .filter_map(|name| control.get(name).map(|value| (name, value.clone())));
        match &*path {
            ReceiptPath::Relay { row, sender_session_id } => {
                let sender = object([
                    ("machineId", text(&row.identity.machine_id)),
                    ("sessionId", text(&row.session_id)),
                    ("name", row.name.clone().into()),
                    ("mode", text("unknown")),
                    ("agent", text("claude")),
                ]);
                let start =
                    [("action", field(control, "action")), ("orig_msg_id", text(message_id)), ("status", status)];
                let dropped = is_dropped.then_some(("dropped_msg_ids", message_ids));
                let body = object([
                    ("targetSessionId", text(sender_session_id)),
                    ("sender", sender),
                    ("control", object(start.into_iter().chain(fields).chain(dropped))),
                ]);
                match self.relay_request("/deliver", Some(&body), None).await {
                    Ok(reply) if reply.get("ok") == Some(&Lossless::Bool(true)) => Outcome::Submitted,
                    Err(error) if error.status.is_none() && self.is_running() => Outcome::Unknown,
                    _ => Outcome::NotSent("target-unavailable"),
                }
            }
            ReceiptPath::Outbox(target) => {
                let start = [
                    ("runtimeSessionId", text(&target.runtime_session_id)),
                    ("pid", Lossless::Number(target.pid.into())),
                    ("procStart", text(&target.proc_start)),
                    ("reference", text(&reference)),
                    ("msgIds", message_ids),
                    ("status", status),
                ];
                let request = object([("exactReceipt", object(start.into_iter().chain(fields)))]);
                match self.write_receipt(target, request).await {
                    Ok(()) => Outcome::Submitted,
                    Err(error) if error.is_unsent => Outcome::NotSent("target-unavailable"),
                    Err(_) => Outcome::Unknown,
                }
            }
        }
    }

    /// Where the receipt goes, the reference of its send, and the messages that it is for.
    fn attempt_of_receipt(
        &self,
        control: &Lossless,
        message_id: &str,
        caller: &str,
        is_dropped: bool,
    ) -> Option<(Rc<ReceiptPath>, String, Vec<String>)> {
        let now = self.now();
        let attempts = &mut self.state_mut().attempts;
        let attempt = attempts.live(message_id, caller, now)?;
        attempt.controls += 1;
        if attempt.controls > CONTROLS_PER_ATTEMPT {
            return None;
        }
        let (path, reference) = (attempt.path.clone(), attempt.reference.clone());
        let mut message_ids = vec![message_id.to_owned()];
        if let Some(Lossless::Array(dropped)) = control.get("dropped_msg_ids").filter(|_| is_dropped) {
            for id in dropped.iter().filter_map(|id| text_of(Some(id))) {
                let is_same = |other: &mut Attempt| other.reference == reference && other.path.is_same(&path);
                if !message_ids.contains(&id) && attempts.live(&id, caller, now).is_some_and(is_same) {
                    message_ids.push(id);
                }
            }
        }
        Some((path, reference, message_ids))
    }

    async fn write_receipt(&self, target: &ReturnTarget, request: Lossless) -> Result<(), OutboxError> {
        let options = self.options();
        if let Some(write) = &options.write_receipt {
            return write(target.messaging_socket_path.clone(), request, target.config_dir.clone()).await;
        }
        #[cfg(unix)]
        if !options.platform.is_windows() {
            let inbox = target.messaging_socket_path.as_deref().unwrap_or_default();
            return super::outbox::write_outbox(inbox, &request, millis(OUTBOX_MS)).await.map(drop);
        }
        self.relay_outbox(target, request).await
    }

    /// Windows: Node cannot prove a pipe server and the engine reads no key file, so the relay writes the receipt.
    async fn relay_outbox(&self, target: &ReturnTarget, request: Lossless) -> Result<(), OutboxError> {
        if !self.is_running() {
            return Err(OutboxError::unsent("The message relay is not running."));
        }
        let socket = target.messaging_socket_path.as_deref().map(|socket| ("messagingSocketPath", text(socket)));
        let start = [("configDir", text(&target.config_dir))].into_iter().chain(socket);
        let body = object(start.chain([("request", request)]));
        let reply = self
            .relay_request("/outbox", Some(&body), Some(OUTBOX_MS))
            .await
            .map_err(|error| OutboxError { is_unsent: error.is_refusal(), message: error.message })?;
        if applied_count(&reply).is_some() {
            return Ok(());
        }
        Err(if reply.get("outcome") == Some(&text("not-sent")) {
            OutboxError::unsent("The relay did not write the receipt.")
        } else {
            OutboxError::written("The message relay sent an invalid reply.")
        })
    }

    /// Phone answers and messages use one bound write. Only a verified free message can carry native input.
    pub fn deliver_bound_phone(
        &self,
        binding: Binding,
        sender: Lossless,
        message: Lossless,
        phone_input: Option<Lossless>,
    ) -> LocalFuture<Result<Outcome, RelayError>> {
        let relay = self.clone();
        run_to_end(async move {
            let start = [("binding", binding_json(&binding)), ("sender", sender), ("message", message)];
            let body = object(start.into_iter().chain(phone_input.map(|input| ("phoneInput", input))));
            let reply = relay.relay_request("/deliver-bound", Some(&body), None).await?;
            bound_reply(&reply).ok_or_else(|| RelayError::new("The message relay sent an invalid reply."))
        })
    }

    /// The Claude config homes of these sources.
    pub async fn homes_of(&self, sources: Vec<AppSource>) -> Result<Vec<RelayHome>, HttpError> {
        let options = self.options();
        let (env, home, registry) = (options.env.clone(), options.engine.home.clone(), options.registry.clone());
        let homes = blocking(move || relay_homes(&sources, &env, &home, &registry)).await;
        homes.map_err(|error| HttpError::new(500, error.to_string()))
    }

    /// `GET /api/relay/homes`
    pub async fn homes(&self, sources: Vec<AppSource>) -> Result<Lossless, HttpError> {
        let group = &self.options().group;
        let own = [("machineId", text(&group.self_id())), ("machineName", text(&group.self_name()))];
        let homes = self.homes_of(sources).await?;
        let homes = Lossless::Array(homes.iter().map(RelayHome::to_json).collect());
        Ok(object(own.into_iter().chain([("homes", homes)])))
    }

    fn prune_on_demand(&self) {
        let now = self.now();
        self.state_mut().on_demand.retain(|row| now - row.used_at_ms < ON_DEMAND_MS);
    }

    /// A session in the current list of its member is live and keeps today's path, so its on-demand row stays out (the row itself
    /// needs only an online member, not a current list). The listed key becomes the row's session ID, so the row keeps its key and name.
    fn is_listed(&self, reference: &str, member: &PollerState) -> bool {
        if !self.has_current_list(member) {
            return false;
        }
        let state = &mut *self.state_mut();
        let Some(row) = state.on_demand.iter_mut().find(|row| row.identity.reference == reference) else {
            return false;
        };
        let list = state.lists.get(&row.identity.machine_id).into_iter().flat_map(|list| &list.peers);
        let live = list.map(|peer| &peer.session_id).find(|id| row.session_ids.contains(id));
        if let Some(live) = live {
            row.session_id.clone_from(live);
        }
        live.is_some()
    }

    /// `GET /api/relay/remote-peers`: the members that answer now.
    /// The on-demand rows come first: the relay keeps at most 32 proxy rows for each Claude home, in this order, and an agent asked
    /// for exactly these sessions.
    pub fn remote_peers(&self) -> Lossless {
        self.prune_on_demand();
        let members = self.others();
        let start = |member: &PollerState| {
            let member = &member.member;
            let names = [("machineId", text(&member.machine_id)), ("machineName", text(&member.name))];
            names.into_iter().chain([("online", Lossless::Bool(true))])
        };
        let rows = self.state().on_demand.clone();
        let mut peers = Vec::new();
        for row in rows {
            let member = members.iter().find(|state| state.member.machine_id == row.identity.machine_id);
            let member = member.filter(|member| member.is_online && !self.is_listed(&row.identity.reference, member));
            peers.extend(member.map(|member| {
                object(start(member).chain([
                    ("sessionId", text(&row.session_id)),
                    ("name", row.name.clone().into()),
                    ("agent", text("claude")),
                    ("status", text("idle")),
                    ("remoteControl", Lossless::Bool(false)),
                ]))
            }));
        }
        for member in members.iter().filter(|member| self.has_current_list(member)) {
            let state = self.state();
            let list = state.lists.get(&member.member.machine_id).into_iter().flat_map(|list| &list.peers);
            peers.extend(list.map(|peer| object(start(member).chain(peer.fields()))));
        }
        object([("peers", Lossless::Array(peers))])
    }

    /// One POST to a member.
    fn post(
        &self,
        member: &PollerState,
        path: &str,
        body: Lossless,
        tls: GroupTls,
        timeout_ms: i64,
        last_address: Option<String>,
    ) -> LocalFuture<Result<ClientReply, ClientError>> {
        let call = member.call(path, tls).post(body);
        let last_address = last_address.unwrap_or_else(|| call.last_address.clone());
        self.options().client.request(PeerCall { timeout: millis(timeout_ms), last_address, ..call })
    }

    async fn resolve_at(
        &self,
        member: &PollerState,
        identity: &Identity,
        tls: GroupTls,
    ) -> Result<ClientReply, ClientError> {
        let body = object([("api", Lossless::Number(2.0)), ("target", target_of(identity))]);
        self.post(member, "/peer/v2/resolve-session", body, tls, RESOLVE_MS, None).await
    }

    /// `asb agent open-session` of a member session: when the member's read-only resolve answers ready, this one session gets a proxy
    /// row. Nothing starts on the member.
    pub fn open_on_demand(&self, session: OnDemandSession) -> LocalFuture<bool> {
        let relay = self.clone();
        run_to_end(async move {
            let OnDemandSession { identity, mut session_ids, name } = session;
            relay.prune_on_demand();
            session_ids.retain(|id| is_uuid(id));
            session_ids.sort_unstable();
            let member = relay.member(&identity.machine_id).filter(|member| member.is_online && relay.is_running());
            let Some((session_id, member)) = session_ids.first().cloned().zip(member) else { return false };
            let Ok(tls) = relay.options().group.tls().await else { return false };
            let resolved = relay.resolve_at(&member, &identity, tls).await;
            if !resolved.is_ok_and(|reply| reply.status == 200 && resolve_reply(&reply.body) == Some(Ok(()))) {
                return false;
            }
            let shown = name.as_slice().iter().map(|unit| if is_control(*unit) { u16::from(b' ') } else { *unit });
            let shown = Units::from(shown.collect::<Vec<u16>>()).trim().slice(0, Some(MAX_SHOWN_NAME)).trim();
            let name = if shown.is_empty() { Units::from("claude") } else { shown };
            let machine_id = identity.machine_id.clone();
            relay.use_on_demand(OnDemandRow { identity, session_id, session_ids, name, used_at_ms: 0 });
            let rows = &mut relay.state_mut().on_demand;
            let mut of_member = rows.iter().enumerate().filter(|(_, row)| row.identity.machine_id == machine_id);
            let oldest = of_member.next().map(|(index, _)| index);
            if of_member.count() >= ON_DEMAND_PER_MEMBER {
                oldest.map(|index| rows.remove(index));
            }
            true
        })
    }

    /// The row is the one that was used last.
    fn use_on_demand(&self, row: OnDemandRow) {
        let used_at_ms = self.now();
        let rows = &mut self.state_mut().on_demand;
        rows.retain(|other| other.identity.reference != row.identity.reference);
        rows.push(OnDemandRow { used_at_ms, ..row });
    }

    /// `POST /api/relay/receipt`: a local Phone drop stays here (`on_phone_drop` gets its message ID and reason); an exact member receipt goes to
    /// that member in one control POST. No v1 request. `sent` says that the request went out.
    pub fn send_receipt(
        &self,
        body: Lossless,
        on_phone_drop: impl FnOnce(&str, &Units) + 'static,
    ) -> LocalFuture<PeerReply> {
        let relay = self.clone();
        run_to_end(async move {
            if !valid_receipt_body(&body) {
                return invalid();
            }
            let machine_id = text_of(body.get("machineId")).unwrap_or_default();
            let control = field(&body, "control");
            if machine_id == relay.options().group.self_id() {
                if let Some(Lossless::String(reason)) = control.get("drop_reason")
                    && !reason.is_empty()
                    && control.get("status") == Some(&text("dropped"))
                {
                    on_phone_drop(&text_of(control.get("orig_msg_id")).unwrap_or_default(), reason);
                }
                return sent(false);
            }
            let Some(member) = relay.member(&machine_id).filter(|member| member.is_online) else { return sent(false) };
            let Ok(tls) = relay.options().group.tls().await else { return sent(false) };
            let body = object([("api", Lossless::Number(2.0)), ("control", control)]);
            let reply = relay.post(&member, "/peer/v2/deliver", body, tls, RECEIPT_POST_MS, None).await;
            sent(reply.is_ok() || reply.is_err_and(|error| error.handed_off))
        })
    }

    /// `POST /api/relay/send`
    pub fn send(&self, body: Lossless) -> LocalFuture<PeerReply> {
        let relay = self.clone();
        run_to_end(async move {
            if !valid_relay_body(&body, true) || sender_machine(&body) != relay.options().group.self_id() {
                return invalid();
            }
            let machine_id = text_of(body.get("machineId")).unwrap_or_default();
            answer(relay.send_to_member(&machine_id, without(body, "machineId")).await)
        })
    }

    async fn send_to_member(&self, machine_id: &str, forward: Lossless) -> Lossless {
        let Some(member) = self.member(machine_id) else { return refused("refused") };
        // A message to an on-demand row takes the exact path, whose deliver can wake the member session.
        self.prune_on_demand();
        let session_id = text_of(forward.get("targetSessionId")).unwrap_or_default();
        let is_target = |row: &&OnDemandRow| row.identity.machine_id == machine_id && row.session_id == session_id;
        let row = self.state().on_demand.iter().find(is_target).cloned().filter(|_| forward.get("message").is_some());
        if let Some(row) = row
            && member.is_online
            && !self.is_listed(&row.identity.reference, &member)
        {
            return self.send_to_row(row, &forward).await;
        }
        if !self.has_current_list(&member) {
            return refused("machine-offline");
        }
        let Ok(tls) = self.options().group.tls().await else { return refused("machine-offline") };
        match self.post(&member, "/peer/v1/deliver", forward, tls, MEMBER_POST_MS, None).await {
            Ok(reply) => member_outcome(reply),
            Err(error) => refused(if error.handed_off { "unknown" } else { "machine-offline" }),
        }
    }

    /// A message to an on-demand row.
    async fn send_to_row(&self, row: OnDemandRow, forward: &Lossless) -> Lossless {
        self.use_on_demand(row.clone());
        let sender = without(field(forward, "sender"), "machineId");
        let path = Rc::new(ReceiptPath::Relay {
            row: row.clone(),
            sender_session_id: text_of(sender.get("sessionId")).unwrap_or_default(),
        });
        let end_at_ms = self.now() + ON_DEMAND_SEND_MS;
        let attempt = |remaining_ms| {
            let exact = Exact {
                identity: row.identity.clone(),
                sender: sender.clone(),
                message: field(forward, "message"),
                remaining_ms,
                path: path.clone(),
                reference: row.identity.reference.clone(),
            };
            self.send_one(exact)
        };
        let mut result = attempt(MEMBER_POST_MS).await;
        // A not-sent answer is proven and deletes the attempt, so the same msgId can go once more: no double delivery.
        let deliver_left_ms = || end_at_ms - self.now() - RESOLVE_MS;
        if result == Outcome::NotSent("binding-expired")
            && MEMBER_POST_MS.min(deliver_left_ms() - ON_DEMAND_RETRY_WAIT_MS) > SHORTEST_WRITE_DELIVER_MS
        {
            sleep(millis(ON_DEMAND_RETRY_WAIT_MS)).await;
            result = attempt(MEMBER_POST_MS.min(deliver_left_ms())).await;
        }
        match result {
            Outcome::Submitted => object([("ok", Lossless::Bool(true)), ("outcome", text("socket-written"))]),
            Outcome::Unknown => refused("unknown"),
            Outcome::NotSent(reason) if ON_DEMAND_REASONS.contains(&reason) => refused(reason),
            Outcome::NotSent(_) => refused("refused"),
        }
    }

    /// The sending side of one exact member send: resolve, then at most one deliver, to the reference's machine only.
    /// Never a v1 request, a second deliver, or another member.
    pub fn send_exact(&self, send: ExactSend) -> LocalFuture<Outcome> {
        let relay = self.clone();
        run_to_end(async move {
            let ExactSend { identity, sender, message, remaining_ms, return_to, receipt_reference } = send;
            let reference = receipt_reference.filter(|text| !text.is_empty());
            let reference = reference.unwrap_or_else(|| identity.reference.clone());
            let path = Rc::new(ReceiptPath::Outbox(return_to));
            relay.send_one(Exact { identity, sender, message, remaining_ms, path, reference }).await
        })
    }

    async fn send_one(&self, send: Exact) -> Outcome {
        let Exact { identity, sender, message, remaining_ms, path, reference } = send;
        let now = self.now();
        let message_id = text_of(message.get("msgId")).unwrap_or_default();
        {
            let attempts = &mut self.state_mut().attempts.0;
            attempts.retain(|_, attempt| attempt.expires_at_ms > now);
            if attempts.contains(&*message_id) {
                return Outcome::NotSent("invalid-request");
            }
        }
        let Some(member) = self.member(&identity.machine_id) else { return Outcome::NotSent("unknown-machine") };
        if !member.is_online {
            return Outcome::NotSent("machine-offline");
        }
        let Ok(tls) = self.options().group.tls().await else { return Outcome::NotSent("machine-offline") };
        let resolved = match self.resolve_at(&member, &identity, tls.clone()).await {
            Ok(resolved) => resolved,
            Err(error) if error.handed_off => return Outcome::NotSent("capability-unknown"),
            Err(_) => return Outcome::NotSent("machine-offline"),
        };
        if let Some(refusal) = refusal_of(resolved.status) {
            return refusal;
        }
        match resolve_reply(&resolved.body).filter(|_| resolved.status == 200) {
            Some(Ok(())) => {}
            Some(Err(reason)) => return Outcome::NotSent(reason),
            None => return Outcome::NotSent("capability-unknown"),
        }
        let deliver_ms = MEMBER_POST_MS.min(remaining_ms);
        if deliver_ms <= 1_000 {
            return Outcome::NotSent("binding-expired");
        }
        let body = object([
            ("api", Lossless::Number(2.0)),
            ("target", target_of(&identity)),
            ("sender", with_machine(sender, &self.options().group.self_id())),
            ("message", message),
            ("remainingMs", Lossless::Number((deliver_ms - 1_000) as f64)),
        ]);
        if !valid_deliver_request(&body, &identity.machine_id) {
            return Outcome::NotSent("invalid-request");
        }
        // Saved before the deliver: the receipt can come before its reply. A not-sent result gives no receipt.
        let expires_at_ms = self.now() + ATTEMPT_MS;
        let fingerprint = member.member.fingerprint.clone();
        self.state_mut()
            .attempts
            .insert(&message_id, Attempt { fingerprint, reference, path, expires_at_ms, controls: 0 });
        let reply = self.post(&member, "/peer/v2/deliver", body, tls, deliver_ms, Some(resolved.address)).await;
        let result = match reply {
            Err(error) if error.handed_off => Outcome::Unknown,
            Err(_) => Outcome::NotSent("machine-offline"),
            Ok(reply) => match (refusal_of(reply.status), reply.status) {
                (Some(refusal), _) => refusal,
                (None, 413) => Outcome::NotSent("too-large"),
                (None, 200) => deliver_reply(&reply.body)
                    .filter(|(_, id)| *id == message_id)
                    .map_or(Outcome::Unknown, |(outcome, _)| outcome),
                _ => Outcome::Unknown,
            },
        };
        if matches!(result, Outcome::NotSent(_)) {
            self.state_mut().attempts.0.remove(&*message_id);
        }
        result
    }
}

/// `ExactSend` with the path of its receipts.
struct Exact {
    identity: Identity,
    sender: Lossless,
    message: Lossless,
    remaining_ms: i64,
    path: Rc<ReceiptPath>,
    reference: String,
}

/// The statuses of a member that prove that it wrote nothing.
fn refusal_of(status: u16) -> Option<Outcome> {
    match status {
        404 => Some(Outcome::NotSent("peer-upgrade-required")),
        400 | 401 | 403 | 410 | 429 => Some(Outcome::NotSent("refused")),
        _ => None,
    }
}

/// `{ ...sender, machineId }`
fn with_machine(sender: Lossless, machine_id: &str) -> Lossless {
    match sender {
        Lossless::Object(mut entries) => {
            entries.insert(Units::from("machineId"), text(machine_id));
            Lossless::Object(entries)
        }
        _ => object([("machineId", text(machine_id))]),
    }
}

fn binding_json(binding: &Binding) -> Lossless {
    json!(binding).into()
}

/// The member routes of the gateway: the ones of the relay, and the Bridge report of the server.
pub struct MemberRelay {
    pub relay: RelaySupervisor,
    pub bridge: Box<dyn Fn() -> Reply>,
}

impl MemberRelay {
    fn reply(reply: LocalFuture<PeerReply>) -> Reply {
        Box::pin(async { Ok(reply.await) })
    }
}

impl RelayRoutes for MemberRelay {
    fn has(&self, route: OptionalRoute) -> bool {
        matches!(route, OptionalRoute::Bridge | OptionalRoute::ResolveExact | OptionalRoute::DeliverExact)
    }

    fn peers(&self) -> Reply {
        Self::reply(self.relay.peer_peers())
    }

    fn deliver(&self, value: Option<Lossless>, caller: String) -> Reply {
        Self::reply(self.relay.peer_deliver(value.unwrap_or(Lossless::Null), &caller))
    }

    fn bridge(&self) -> Reply {
        (self.bridge)()
    }

    fn resolve_exact(&self, value: Option<Lossless>, _caller: String) -> Reply {
        Self::reply(self.relay.peer_resolve_exact(value.unwrap_or(Lossless::Null)))
    }

    fn deliver_exact(&self, value: Option<Lossless>, caller: String) -> Reply {
        Self::reply(self.relay.peer_deliver_exact(value.unwrap_or(Lossless::Null), &caller))
    }
}
