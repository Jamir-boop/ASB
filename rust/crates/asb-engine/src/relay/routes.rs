//! The handlers of the member routes and the loopback routes of the relay, and the sending side of a message to a member. The wire replies and the
//! order of their checks are the contract with the other machines and with the ASB Bridge.

use std::rc::Rc;
use std::time::Duration;

use asb_core::js;
use asb_core::local_http::exact_keys;
use asb_core::machine_group::machine_id_of;
use asb_core::process::random_uuid;
use asb_core::references::is_uuid;
use asb_core::sources::AppSource;
use serde_json::{Value, json};
use tokio::time::sleep;

use super::checks::{
    Outcome, Peer, applied_count, bound_reply, deliver_reply, known_reason, member_outcome, peer_list, refused,
    remaining_ms, resolve_reply, target_reference, valid_deliver_request, valid_receipt_body, valid_receipt_request,
    valid_relay_body, valid_relay_reply, valid_resolve_request,
};
use super::homes::{RelayHome, relay_homes};
use super::outbox::OutboxError;
use super::supervisor::{BindRequest, RELAY_DELIVER_MS, RelayError, RelaySupervisor, Wake};
use crate::HttpError;
use crate::gateway::PeerReply;
use crate::group::{GroupTls, PeerCall, PollerState, Reply};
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
    name: String,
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
    pub name: String,
}

/// One message to one session of a member.
#[derive(Clone, Debug)]
pub struct ExactSend {
    pub identity: Identity,
    /// `{ sessionId, name, mode, agent }`
    pub sender: Value,
    /// `{ msgId, text, hopChain }`
    pub message: Value,
    pub remaining_ms: i64,
    /// The receipts of the member go to the outbox of the receiver of the sending task.
    pub return_to: ReturnTarget,
    /// The reference that the task gave, when it is not the full one.
    pub receipt_reference: Option<String>,
}

fn answer(body: Value) -> PeerReply {
    PeerReply { status: 200, body }
}

fn invalid() -> PeerReply {
    PeerReply::new(400, json!({ "error": "Invalid relay request." }))
}

fn wrong_machine() -> PeerReply {
    PeerReply::new(403, json!({ "error": "The sender machine does not match." }))
}

/// The object without its `machineId`.
fn without_machine(mut value: Value) -> Value {
    if let Some(entries) = value.as_object_mut() {
        entries.shift_remove("machineId");
    }
    value
}

/// `{ api: 2, msgId, outcome, reason? }`
fn exact_answer(message_id: &str, outcome: Outcome) -> PeerReply {
    let mut body = json!({ "api": 2, "msgId": message_id, "outcome": outcome.name() });
    if let Some(reason) = outcome.reason() {
        body["reason"] = reason.into();
    }
    answer(body)
}

fn sent(sent: bool) -> PeerReply {
    answer(json!({ "sent": sent }))
}

fn target_of(identity: &Identity) -> Value {
    json!({ "sourceId": identity.source_id, "scopeTag": identity.scope_tag, "type": identity.kind.name(),
        "appId": identity.app_id })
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
            answer(json!({ "peers": peers.iter().map(Peer::to_json).collect::<Vec<_>>() }))
        })
    }

    /// `POST /peer/v1/deliver`; `caller` is the fingerprint of the member certificate.
    pub fn peer_deliver(&self, value: Value, caller: &str) -> LocalFuture<PeerReply> {
        let (relay, caller) = (self.clone(), machine_id_of(caller).to_owned());
        run_to_end(async move {
            if !valid_relay_body(&value, false) {
                return invalid();
            }
            if value["sender"]["machineId"] != caller {
                return wrong_machine();
            }
            let reply = relay.relay_request("/deliver", Some(&value), None).await;
            answer(reply.ok().filter(valid_relay_reply).unwrap_or_else(|| refused("target-unavailable")))
        })
    }

    async fn bind(&self, value: &Value, request: BindRequest) -> Result<Binding, &'static str> {
        let reference = target_reference(&value["target"], &self.options().group.self_id());
        let reference = reference.ok_or("target-unavailable")?.to_string();
        let bound = self.options().binder.bind(BindRequest { reference, ..request }).await;
        bound.map_err(|code| known_reason(code).unwrap_or("target-unavailable"))
    }

    /// `POST /peer/v2/resolve-session`: read-only, the member says if it can send to this one session now.
    pub fn peer_resolve_exact(&self, value: Value) -> LocalFuture<PeerReply> {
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
                Err(reason) => reason,
                Ok(_) if !relay.is_running() => "relay-unavailable",
                Ok(_) => return answer(json!({ "api": 2, "outcome": "ready" })),
            };
            answer(json!({ "api": 2, "outcome": "unavailable", "reason": reason }))
        })
    }

    /// `POST /peer/v2/deliver`: one bound write through the relay, inside the sender's deadline, or (with exactly `api` and
    /// `control`) the receipt of an exact send of this engine.
    pub fn peer_deliver_exact(&self, value: Value, caller: &str) -> LocalFuture<PeerReply> {
        let (relay, caller) = (self.clone(), caller.to_owned());
        run_to_end(async move {
            if exact_keys(&value, &["api", "control"], &[]) {
                return relay.peer_receipt(&value, &caller).await;
            }
            let remaining = remaining_ms(&value);
            let is_valid = valid_deliver_request(&value, &relay.options().group.self_id());
            let Some(remaining) = remaining.filter(|_| is_valid) else { return invalid() };
            if value["sender"]["machineId"] != machine_id_of(&caller) {
                return wrong_machine();
            }
            let message_id = value["message"]["msgId"].as_str().unwrap_or_default();
            exact_answer(message_id, relay.deliver_bound_member(&value, message_id, remaining).await)
        })
    }

    async fn deliver_bound_member(&self, value: &Value, message_id: &str, remaining: i64) -> Outcome {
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
        let binding = Binding { expires_at_ms, ..binding };
        let body = json!({ "binding": binding, "sender": value["sender"], "message": value["message"] });
        match self.relay_request("/deliver-bound", Some(&body), Some(deadline - self.now())).await {
            Ok(reply) => bound_reply(&reply).unwrap_or(Outcome::Unknown),
            Err(error) if error.is_refusal() => Outcome::NotSent("relay-unavailable"),
            Err(_) => Outcome::Unknown,
        }
    }

    /// The control variant of `POST /peer/v2/deliver`: the receipt of the member for an exact send of this engine. Every failed
    /// check gives the same reply, so the route does not show which message IDs exist.
    async fn peer_receipt(&self, value: &Value, caller: &str) -> PeerReply {
        if !valid_receipt_request(value) {
            return invalid();
        }
        let control = &value["control"];
        let message_id = control["orig_msg_id"].as_str().unwrap_or_default();
        exact_answer(message_id, self.write_member_receipt(control, message_id, caller).await)
    }

    async fn write_member_receipt(&self, control: &Value, message_id: &str, caller: &str) -> Outcome {
        let is_dropped = control["status"] == "dropped";
        let found = self.attempt_of_receipt(control, message_id, caller, is_dropped);
        let Some((path, reference, message_ids)) = found else { return Outcome::NotSent("binding-expired") };
        let add_fields = |receipt: &mut Value| {
            for name in ["status_detail", "reason", "drop_reason"] {
                if let Some(value) = control.get(name) {
                    receipt[name] = value.clone();
                }
            }
        };
        match &*path {
            ReceiptPath::Relay { row, sender_session_id } => {
                let sender = json!({ "machineId": row.identity.machine_id, "sessionId": row.session_id, "name": row.name,
                    "mode": "unknown", "agent": "claude" });
                let mut receipt = json!({ "action": control["action"], "orig_msg_id": message_id,
                    "status": control["status"] });
                add_fields(&mut receipt);
                if is_dropped {
                    receipt["dropped_msg_ids"] = message_ids.into();
                }
                let body = json!({ "targetSessionId": sender_session_id, "sender": sender, "control": receipt });
                if !self.is_running() {
                    return Outcome::NotSent("target-unavailable");
                }
                match self.relay_request("/deliver", Some(&body), None).await {
                    Ok(reply) if reply["ok"] == true => Outcome::Submitted,
                    Err(error) if !error.is_refusal() => Outcome::Unknown,
                    _ => Outcome::NotSent("target-unavailable"),
                }
            }
            ReceiptPath::Outbox(target) => {
                let mut receipt = json!({ "runtimeSessionId": target.runtime_session_id, "pid": target.pid,
                    "procStart": target.proc_start, "reference": reference, "msgIds": message_ids,
                    "status": control["status"] });
                add_fields(&mut receipt);
                match self.write_receipt(target, json!({ "exactReceipt": receipt })).await {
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
        control: &Value,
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
        let dropped = control["dropped_msg_ids"].as_array().filter(|_| is_dropped);
        for id in dropped.into_iter().flatten().filter_map(Value::as_str) {
            let is_same = |other: &mut Attempt| other.reference == reference && other.path.is_same(&path);
            if !message_ids.iter().any(|known| known == id) && attempts.live(id, caller, now).is_some_and(is_same) {
                message_ids.push(id.to_owned());
            }
        }
        Some((path, reference, message_ids))
    }

    async fn write_receipt(&self, target: &ReturnTarget, request: Value) -> Result<(), OutboxError> {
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
    async fn relay_outbox(&self, target: &ReturnTarget, request: Value) -> Result<(), OutboxError> {
        if !self.is_running() {
            return Err(OutboxError::unsent("The message relay is not running."));
        }
        let mut body = json!({ "configDir": target.config_dir });
        if let Some(socket) = &target.messaging_socket_path {
            body["messagingSocketPath"] = socket.as_str().into();
        }
        body["request"] = request;
        let reply = self
            .relay_request("/outbox", Some(&body), Some(OUTBOX_MS))
            .await
            .map_err(|error| OutboxError { is_unsent: error.is_refusal(), message: error.message })?;
        if applied_count(&reply).is_some() {
            return Ok(());
        }
        Err(if reply["outcome"] == "not-sent" {
            OutboxError::unsent("The relay did not write the receipt.")
        } else {
            OutboxError::written("The message relay sent an invalid reply.")
        })
    }

    /// Phone answers and messages use one bound write. Only a verified free message can carry native input.
    pub fn deliver_bound_phone(
        &self,
        binding: Binding,
        sender: Value,
        message: Value,
        phone_input: Option<Value>,
    ) -> LocalFuture<Result<Outcome, RelayError>> {
        let relay = self.clone();
        run_to_end(async move {
            let mut body = json!({ "binding": binding, "sender": sender, "message": message });
            if let Some(input) = phone_input {
                body["phoneInput"] = input;
            }
            let reply = relay.relay_request("/deliver-bound", Some(&body), None).await?;
            bound_reply(&reply).ok_or_else(|| RelayError::new("The message relay sent an invalid reply."))
        })
    }

    /// The Claude config homes of these sources.
    pub async fn homes_of(&self, sources: Vec<AppSource>) -> Result<Vec<RelayHome>, HttpError> {
        let options = self.options();
        let (env, home, registry) = (options.env.clone(), options.home.clone(), options.registry.clone());
        let homes = blocking(move || relay_homes(&sources, &env, &home, &registry)).await;
        homes.map_err(|error| HttpError::new(500, error.to_string()))
    }

    /// `GET /api/relay/homes`
    pub async fn homes(&self, sources: Vec<AppSource>) -> Result<Value, HttpError> {
        let group = &self.options().group;
        let (machine_id, machine_name) = (group.self_id(), group.self_name());
        let homes: Vec<Value> = self.homes_of(sources).await?.iter().map(RelayHome::to_json).collect();
        Ok(json!({ "machineId": machine_id, "machineName": machine_name, "homes": homes }))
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
    pub fn remote_peers(&self) -> Value {
        self.prune_on_demand();
        let members = self.others();
        let peer_json = |member: &PollerState, peer: &Peer| {
            json!({ "machineId": member.member.machine_id, "machineName": member.member.name, "online": true,
                "sessionId": peer.session_id, "name": peer.name, "agent": peer.agent, "status": peer.status,
                "remoteControl": peer.remote_control })
        };
        let rows = self.state().on_demand.clone();
        let mut peers = Vec::new();
        for row in rows {
            let member = members.iter().find(|state| state.member.machine_id == row.identity.machine_id);
            let member = member.filter(|member| member.is_online && !self.is_listed(&row.identity.reference, member));
            peers.extend(member.map(|member| {
                let (agent, status) = ("claude".into(), "idle".into());
                peer_json(
                    member,
                    &Peer { session_id: row.session_id, name: row.name, agent, status, remote_control: false },
                )
            }));
        }
        for member in members.iter().filter(|member| self.has_current_list(member)) {
            let state = self.state();
            let list = state.lists.get(&member.member.machine_id).into_iter().flat_map(|list| &list.peers);
            peers.extend(list.map(|peer| peer_json(member, peer)));
        }
        json!({ "peers": peers })
    }

    /// One POST to a member.
    fn post(
        &self,
        member: &PollerState,
        path: &str,
        body: Value,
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
        let body = json!({ "api": 2, "target": target_of(identity) });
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
            let shown = name.replace(char::is_control, " ");
            let shown = js::trim(js::utf16_slice(js::trim(&shown), 0, Some(MAX_SHOWN_NAME)));
            let name = if shown.is_empty() { "claude" } else { shown }.to_owned();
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

    /// `/api/relay/receipt` of the relay: a local Phone drop stays here (`on_phone_drop` gets its message ID and reason); an exact member receipt goes to
    /// that member in one control POST. No v1 request. `sent` says that the request went out.
    pub fn send_receipt(
        &self,
        body: Value,
        on_phone_drop: impl FnOnce(&str, &str) + 'static,
    ) -> LocalFuture<PeerReply> {
        let relay = self.clone();
        run_to_end(async move {
            if !valid_receipt_body(&body) {
                return invalid();
            }
            let machine_id = body["machineId"].as_str().unwrap_or_default();
            let control = &body["control"];
            if machine_id == relay.options().group.self_id() {
                if let Some(reason) = control["drop_reason"].as_str().filter(|reason| !reason.is_empty())
                    && control["status"] == "dropped"
                {
                    on_phone_drop(control["orig_msg_id"].as_str().unwrap_or_default(), reason);
                }
                return sent(false);
            }
            let Some(member) = relay.member(machine_id).filter(|member| member.is_online) else { return sent(false) };
            let Ok(tls) = relay.options().group.tls().await else { return sent(false) };
            let body = json!({ "api": 2, "control": control });
            let reply = relay.post(&member, "/peer/v2/deliver", body, tls, RECEIPT_POST_MS, None).await;
            sent(reply.is_ok() || reply.is_err_and(|error| error.handed_off))
        })
    }

    /// `POST /api/relay/send`
    pub fn send(&self, body: Value) -> LocalFuture<PeerReply> {
        let relay = self.clone();
        run_to_end(async move {
            if !valid_relay_body(&body, true) || body["sender"]["machineId"] != relay.options().group.self_id() {
                return invalid();
            }
            let machine_id = body["machineId"].as_str().unwrap_or_default().to_owned();
            answer(relay.send_to_member(&machine_id, without_machine(body)).await)
        })
    }

    async fn send_to_member(&self, machine_id: &str, forward: Value) -> Value {
        let Some(member) = self.member(machine_id) else { return refused("refused") };
        // A message to an on-demand row takes the exact path, whose deliver can wake the member session.
        self.prune_on_demand();
        let session_id = &forward["targetSessionId"];
        let is_target = |row: &&OnDemandRow| row.identity.machine_id == machine_id && *session_id == row.session_id;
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
    async fn send_to_row(&self, row: OnDemandRow, forward: &Value) -> Value {
        self.use_on_demand(row.clone());
        let sender = without_machine(forward["sender"].clone());
        let path = Rc::new(ReceiptPath::Relay {
            row: row.clone(),
            sender_session_id: sender["sessionId"].as_str().unwrap_or_default().to_owned(),
        });
        let end_at_ms = self.now() + ON_DEMAND_SEND_MS;
        let attempt = |remaining_ms| {
            let exact = Exact {
                identity: row.identity.clone(),
                sender: sender.clone(),
                message: forward["message"].clone(),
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
            Outcome::Submitted => json!({ "ok": true, "outcome": "socket-written" }),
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
        let Exact { identity, mut sender, message, remaining_ms, path, reference } = send;
        let now = self.now();
        let message_id = message["msgId"].as_str().unwrap_or_default();
        {
            let attempts = &mut self.state_mut().attempts.0;
            attempts.retain(|_, attempt| attempt.expires_at_ms > now);
            if attempts.contains(message_id) {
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
        sender["machineId"] = self.options().group.self_id().into();
        let body = json!({ "api": 2, "target": target_of(&identity), "sender": sender, "message": message,
            "remainingMs": deliver_ms - 1_000 });
        if !valid_deliver_request(&body, &identity.machine_id) {
            return Outcome::NotSent("invalid-request");
        }
        // Saved before the deliver: the receipt can come before its reply. A not-sent result gives no receipt.
        let expires_at_ms = self.now() + ATTEMPT_MS;
        let fingerprint = member.member.fingerprint.clone();
        self.state_mut()
            .attempts
            .insert(message_id, Attempt { fingerprint, reference, path, expires_at_ms, controls: 0 });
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
            self.state_mut().attempts.0.remove(message_id);
        }
        result
    }
}

/// `ExactSend` with the path of its receipts.
struct Exact {
    identity: Identity,
    sender: Value,
    message: Value,
    remaining_ms: i64,
    path: Rc<ReceiptPath>,
    reference: String,
}

/// The statuses of a member that prove that it wrote nothing.
fn refusal_of(status: u16) -> Option<Outcome> {
    match status {
        // The member has no relay now.
        404 => Some(Outcome::NotSent("relay-unavailable")),
        400 | 401 | 403 | 410 | 429 => Some(Outcome::NotSent("refused")),
        _ => None,
    }
}

/// The member routes of the gateway: the ones of the relay, and the Bridge report of the server.
pub struct MemberRelay {
    pub relay: RelaySupervisor,
    pub bridge: Box<dyn Fn() -> Reply>,
}
