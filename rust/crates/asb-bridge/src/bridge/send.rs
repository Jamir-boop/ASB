//! Outbound message and reference sending, remote/member relay calls, exact receipts,
//! hop-chain derivation, and control/peer frame writes for `Bridge`.

use std::collections::HashSet;
use std::io;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::claude::registry::is_phone_name;
use asb_core::path::resolve_here;
use asb_core::platform::Platform;
use asb_core::process::random_uuid;
use rusqlite::{OptionalExtension as _, params};
use serde_json::{Value, json};

use super::db::{cell_text, sqlite_err};
use super::{Bridge, Policy, SendResult, control_frame};

use crate::engine_client::{EngineRequest, EngineRuntime, RemotePeer, engine_request, engine_runtime, remote_peers};
use crate::guard::transaction;
use crate::host::LatestInput;
use crate::outbound::{
    Binding, BoundCode, ExactReceipt, binding_schema, bound_peer, refuse, send_bound, send_bound_via_receiver,
    send_via_receiver,
};
use crate::peer::{
    Peer, SendError, SendOptions, SendRefused, Sender, find_peer, hop_chain, is_connector_name, is_known_mode,
    peer_address, peers, send_frames, serialize_frame, user_frame,
};
use crate::zod::{self, Field, Schema, TextRule};

fn engine_unavailable() -> SendRefused {
    SendRefused::new("The local ASB engine did not answer. Nothing sent (engine-unavailable).")
}

fn remote_refusal(reason: &str, machine: &str) -> String {
    match reason {
        "machine-offline" => format!("{machine} is not reachable. Nothing sent."),
        "too-large" => "Message too large for the other machine. Nothing sent.".into(),
        "rate-limited" => "Too many messages to this session just now. Nothing sent; wait or batch the text.".into(),
        "refused" => format!("{machine} refused the message. Nothing sent."),
        _ => format!("{machine} refused the message. Nothing sent."),
    }
}

fn relay_reply_schema() -> Schema {
    Schema::Union(vec![
        Schema::Strict(vec![
            ("ok", Field::Needed(zod::literal(true))),
            ("outcome", Field::Needed(zod::literal("socket-written"))),
        ]),
        Schema::Strict(vec![
            ("ok", Field::Needed(zod::literal(false))),
            (
                "reason",
                Field::Needed(zod::one_of(&[
                    "machine-offline",
                    "target-unavailable",
                    "too-large",
                    "rate-limited",
                    "refused",
                    "unknown",
                ])),
            ),
        ]),
    ])
}

fn bound_reply_schema() -> Schema {
    Schema::Union(vec![
        Schema::Strict(vec![
            ("apiVersion", Field::Needed(zod::literal(1))),
            ("ok", Field::Needed(zod::literal(true))),
            ("pid", Field::Needed(zod::positive_int())),
            ("binding", Field::Needed(binding_schema())),
        ]),
        Schema::Strict(vec![
            ("apiVersion", Field::Needed(zod::literal(1))),
            ("ok", Field::Needed(zod::literal(false))),
            ("code", Field::Needed(zod::matching("^[a-z][a-z-]{0,63}$"))),
            ("message", Field::Needed(Schema::Text(vec![TextRule::Min(1), TextRule::Max(512)]))),
        ]),
    ])
}

fn member_reply_schema() -> Schema {
    Schema::Union(vec![
        Schema::Strict(vec![
            ("apiVersion", Field::Needed(zod::literal(1))),
            ("pid", Field::Needed(zod::positive_int())),
            ("msgId", Field::Needed(zod::uuid())),
            ("outcome", Field::Needed(zod::one_of(&["submitted", "unknown"]))),
        ]),
        Schema::Strict(vec![
            ("apiVersion", Field::Needed(zod::literal(1))),
            ("pid", Field::Needed(zod::positive_int())),
            ("msgId", Field::Needed(zod::uuid())),
            ("outcome", Field::Needed(zod::literal("not-sent"))),
            ("code", Field::Needed(zod::matching("^[a-z][a-z-]{0,63}$"))),
            ("message", Field::Needed(Schema::Text(vec![TextRule::Min(1), TextRule::Max(512)]))),
        ]),
    ])
}

/// True when `session_id` belongs to a write-only phone or AI-account relay row in `config_dir`.
fn is_phone_row(config_dir: &str, session_id: &str) -> io::Result<bool> {
    Ok(peers(config_dir)?.into_iter().any(|peer| {
        peer.session_id == session_id && peer.is_relay() && (is_phone_name(&peer.name) || is_connector_name(&peer.name))
    }))
}

impl Bridge {
    /// Sends a message and/or idle subscription to a peer identified by `session_id`.
    pub async fn send_message(
        &self,
        session_id: &str,
        text: Option<&str>,
        notify_when_idle: bool,
    ) -> Result<SendResult, SendError> {
        let bridge = self.clone();
        let session_id = session_id.to_owned();
        let text = text.filter(|t| !t.is_empty()).map(str::to_owned);
        self.exclusive(async move { bridge.send_message_locked(&session_id, text.as_deref(), notify_when_idle).await })
            .await
    }

    async fn send_message_locked(
        &self,
        session_id: &str,
        text: Option<&str>,
        notify_when_idle: bool,
    ) -> Result<SendResult, SendError> {
        self.expire_subscriptions().await?;
        if session_id == self.0.thread_id {
            return Err(io::Error::other("Cannot send to this task itself").into());
        }
        if is_phone_row(&self.0.config_dir, session_id)? {
            let _ = self.receiver()?;
            if notify_when_idle {
                return Err(io::Error::other("Phone has no idle state. Nothing sent.").into());
            }
            return Ok(SendResult { message_id: None, subscription_id: None, status: Some("recorded".into()) });
        }
        let has_local = peers(&self.0.config_dir)?.iter().any(|peer| peer.session_id == session_id && !peer.is_relay());
        if !has_local && let Some(runtime) = engine_runtime(&self.active_env(), Platform::CURRENT) {
            let listed = remote_peers(&runtime)
                .await
                .map_err(|_| io::Error::other("ASB cannot list the sessions on the other machines. Nothing sent."))?;
            let matches: Vec<RemotePeer> = listed.into_iter().filter(|peer| peer.session_id == session_id).collect();
            let machines: HashSet<&str> = matches.iter().map(|peer| peer.machine_id.as_str()).collect();
            if machines.len() > 1 {
                return Err(io::Error::other(format!(
                    "More than one other machine has session {session_id}. Nothing sent."
                ))
                .into());
            }
            if let Some(target) = matches.into_iter().next() {
                return self.send_remote(&runtime, &target, text, notify_when_idle).await;
            }
        }
        let peer = find_peer(&self.0.config_dir, session_id)?;
        self.send_local(&peer, session_id, text, notify_when_idle, None, None).await
    }

    /// Sends a message and/or idle subscription to one exact session identified by its `reference`.
    pub async fn send_reference(
        &self,
        reference: &str,
        text: Option<&str>,
        notify_when_idle: bool,
    ) -> Result<SendResult, SendError> {
        let bridge = self.clone();
        let reference = reference.to_owned();
        let text = text.filter(|t| !t.is_empty()).map(str::to_owned);
        self.exclusive(async move { bridge.send_reference_locked(&reference, text.as_deref(), notify_when_idle).await })
            .await
    }

    async fn send_reference_locked(
        &self,
        reference: &str,
        text: Option<&str>,
        notify_when_idle: bool,
    ) -> Result<SendResult, SendError> {
        static BOUND_REPLY: LazyLock<Schema> = LazyLock::new(bound_reply_schema);
        self.expire_subscriptions().await?;
        if text.is_none() && !notify_when_idle {
            return Err(io::Error::other("A message or notify_when_idle is required").into());
        }
        let _ = self.receiver()?;
        let id = text.map(|_| random_uuid());
        let subscription_id = notify_when_idle.then(random_uuid);
        let msg_id = id.as_deref().or(subscription_id.as_deref()).unwrap_or_default().to_owned();
        let runtime = engine_runtime(&self.active_env(), Platform::CURRENT).ok_or_else(engine_unavailable)?;
        let config_dir = resolve_here(&self.0.config_dir).map_err(|_| engine_unavailable())?;
        let caller = json!({ "runtimeSessionId": self.0.thread_id, "configDir": config_dir });
        let mut body = json!({ "reference": reference, "caller": caller, "msgId": msg_id, "remainingMs": 10_000,
            "hostCheck": true });
        if cfg!(windows) {
            body["pipeProof"] = true.into();
        }
        let request =
            EngineRequest { is_post: true, body: Some(&body), timeout: Some(Duration::from_secs(5)), signal: None };
        let reply = engine_request(&runtime, "/api/agent/resolve-bound", request)
            .await
            .ok()
            .and_then(|value| BOUND_REPLY.fit(&value))
            .ok_or_else(engine_unavailable)?;
        if reply["ok"] == false {
            let code = reply["code"].as_str().unwrap_or_default();
            let message = reply["message"].as_str().unwrap_or_default();
            if code == "member-target" {
                if notify_when_idle {
                    return Err(SendRefused::new(
                        "Idle subscriptions do not work across machines yet. Nothing sent (remote-idle-unsupported).",
                    )
                    .into());
                }
                return match (id.as_deref(), text) {
                    (Some(id), Some(text)) => self.send_member(&runtime, reference, id, text).await,
                    _ => Err(io::Error::other("A message or notify_when_idle is required").into()),
                };
            }
            return Err(SendRefused::new(format!("{message} Nothing sent ({code}).")).into());
        }
        let pid = reply["pid"].as_f64().unwrap_or(0.0);
        let binding = reply.get("binding").and_then(Binding::from_checked).ok_or_else(engine_unavailable)?;
        if pid != f64::from(runtime.pid) || binding.msg_id != msg_id {
            return Err(engine_unavailable().into());
        }
        if binding.runtime_session_id == self.0.thread_id {
            return Err(io::Error::other("Cannot send to this task itself").into());
        }
        let peer = bound_peer(&self.0.config_dir, &binding)?.ok_or_else(|| refuse(BoundCode::TargetChanged))?;
        let target_session = binding.runtime_session_id.clone();
        self.send_local(&peer, &target_session, text, notify_when_idle, Some(&binding), Some((id, subscription_id)))
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_local(
        &self,
        peer: &Peer,
        session_id: &str,
        text: Option<&str>,
        notify_when_idle: bool,
        binding: Option<&Binding>,
        ids: Option<(Option<String>, Option<String>)>,
    ) -> Result<SendResult, SendError> {
        let (id, subscription_id) =
            ids.unwrap_or_else(|| (text.map(|_| random_uuid()), notify_when_idle.then(random_uuid)));
        if text.is_none() && !notify_when_idle {
            return Err(io::Error::other("A message or notify_when_idle is required").into());
        }
        if notify_when_idle
            && (!peer.peer_features.iter().any(|feature| feature == "notify_idle") || self.policy()? == Policy::Refuse)
        {
            return Err(io::Error::other(
                "Idle subscription unavailable: target must support notify_idle and this inbox must not refuse incoming notices",
            )
            .into());
        }
        let receiver = self.receiver()?;
        let address = peer_address(&receiver.messaging_socket_path);
        let mut frames: Vec<Value> = Vec::new();
        let message_frame = match (&id, text) {
            (Some(id), Some(text)) => {
                // Read mode and hop token before awaiting outgoing_hops() so that a concurrent update_runtime does not change them.
                let mode = self.runtime()?.mode;
                let hop_token = self.own_hop()?;
                let hops = self.outgoing_hops().await?;
                let sender = Sender {
                    address: &address,
                    name: &receiver.name,
                    session_id: &self.0.thread_id,
                    mode: &mode,
                    token: hop_token.as_deref(),
                };
                let frame = user_frame(&peer.session_id, &sender, id, text, &hops);
                let _ = serialize_frame(&frame)?;
                Some(frame)
            }
            _ => None,
        };
        if let Some(sub_id) = &subscription_id {
            let _ = self.subscribe(sub_id, peer, "out")?;
        }
        if let (Some(id), Some(text), Some(frame)) = (&id, text, message_frame) {
            let peer_addr = peer_address(&peer.messaging_socket_path);
            self.run(
                "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start) \
                 VALUES (?,?,'out',?,'submitting',?,?)",
                params![id, session_id, text, peer_addr, peer.proc_start],
            )?;
            frames.push(frame);
        }
        if let Some(sub_id) = &subscription_id {
            let mode = self.runtime()?.mode;
            frames.push(json!({ "msgV": 1, "type": "control", "action": "notify_when_idle", "msg_id": sub_id,
                "from": address, "from_mode": mode }));
        }
        // Keep the post-send UPDATE inside the same Result block as the write so a DB error after
        // the write transitions to `unknown` rather than leaking a raw SQLite error.
        let outcome: Result<(), SendError> = async {
            let wrote = match binding {
                Some(binding) => self.write_bound(binding, &frames).await?,
                None => self.write_peer(peer, &frames, None).await?,
            };
            if !wrote {
                return Err(SendError::Failed(io::Error::other("Receiver stopped before writing")));
            }
            if let Some(id) = &id {
                self.run("UPDATE messages SET status='socket-written' WHERE id=? AND status='submitting'", [id])?;
            }
            Ok(())
        }
        .await;
        match outcome {
            Ok(()) => {}
            Err(SendError::Refused(refused)) => {
                if let Some(id) = &id {
                    self.run("UPDATE messages SET status='not-sent' WHERE id=? AND status='submitting'", [id])?;
                }
                if let Some(sub_id) = &subscription_id {
                    self.run("UPDATE idle_requests SET status='expired' WHERE id=?", [sub_id])?;
                }
                return Err(SendError::Refused(refused));
            }
            Err(SendError::Failed(_)) => {
                if let Some(id) = &id {
                    self.run("UPDATE messages SET status='unknown' WHERE id=? AND status='submitting'", [id])?;
                }
                if let Some(sub_id) = &subscription_id {
                    self.run("UPDATE idle_requests SET status='unknown' WHERE id=? AND status='waiting'", [sub_id])?;
                }
                let shown_id = id.as_deref().or(subscription_id.as_deref()).unwrap_or_default();
                return Err(io::Error::other(format!(
                    "Send outcome unknown for {shown_id}; inspect status before sending again"
                ))
                .into());
            }
        }
        let status = match &id {
            Some(id) => self.with_db(|db| {
                db.query_row("SELECT status FROM messages WHERE id=?", [id], |row| Ok(cell_text(row, 0)))
                    .optional()
                    .map_err(sqlite_err)
            })?,
            None => Some("socket-written".into()),
        };
        Ok(SendResult { message_id: id, subscription_id, status })
    }

    async fn outgoing_hops(&self) -> Result<Vec<String>, SendError> {
        let inputs = self.sync_inputs().await?;
        let latest = match inputs.latest {
            LatestInput::Unknown => {
                return Err(SendRefused::new("Cannot determine the current input origin; no message was sent").into());
            }
            LatestInput::None => return Ok(Vec::new()),
            LatestInput::Input(input) => input,
        };
        let text = self.with_db(|db| {
            db.query_row(
                "SELECT text FROM messages WHERE direction='in' AND kind='message' AND phone_input=0 AND native_input_id=?",
                [&latest.id],
                |row| Ok(cell_text(row, 0)),
            )
            .optional()
            .map_err(sqlite_err)
        })?;
        Ok(text.map(|t| hop_chain(&t)).unwrap_or_default())
    }

    async fn remote_start(
        &self,
        session_id: &str,
        id: &str,
        text: &str,
    ) -> Result<(Peer, Vec<String>, String), SendError> {
        let receiver = self.receiver()?;
        let address = peer_address(&receiver.messaging_socket_path);
        let mode = self.runtime()?.mode;
        let mut hops = self.outgoing_hops().await?;
        if let Some(own) = self.own_hop()?.filter(|token| !token.is_empty()) {
            hops.push(own);
        }
        if hops.len() > 32 {
            hops.drain(0..hops.len() - 32);
        }
        let sender =
            Sender { address: &address, name: &receiver.name, session_id: &self.0.thread_id, mode: &mode, token: None };
        let _ = serialize_frame(&user_frame(session_id, &sender, id, text, &hops))?;
        let wire_mode = if is_known_mode(&mode) { mode } else { "unknown".into() };
        Ok((receiver, hops, wire_mode))
    }

    fn remote_written(&self, id: &str) -> io::Result<SendResult> {
        self.run("UPDATE messages SET status='socket-written' WHERE id=? AND status='submitting'", [id])?;
        let status = self.with_db(|db| {
            db.query_row("SELECT status FROM messages WHERE id=?", [id], |row| Ok(cell_text(row, 0)))
                .optional()
                .map_err(sqlite_err)
        })?;
        Ok(SendResult { message_id: Some(id.to_owned()), subscription_id: None, status })
    }

    async fn send_member(
        &self,
        runtime: &EngineRuntime,
        reference: &str,
        id: &str,
        text: &str,
    ) -> Result<SendResult, SendError> {
        static MEMBER_REPLY: LazyLock<Schema> = LazyLock::new(member_reply_schema);
        let (_, hops, mode) = self.remote_start(&random_uuid(), id, text).await?;
        self.run(
            "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start) \
             VALUES (?,?,'out',?,'submitting',NULL,NULL)",
            params![id, reference, text],
        )?;
        let reply: Option<Value> = async {
            let config_dir = resolve_here(&self.0.config_dir).ok()?;
            let body = json!({
                "reference": reference,
                "caller": { "runtimeSessionId": self.0.thread_id, "configDir": config_dir },
                "mode": mode,
                "message": { "msgId": id, "text": text, "hopChain": hops },
                "remainingMs": 10_000
            });
            let request = EngineRequest {
                is_post: true,
                body: Some(&body),
                timeout: Some(Duration::from_secs(16)),
                signal: None,
            };
            let value = engine_request(runtime, "/api/agent/send-member", request).await.ok()?;
            let checked = MEMBER_REPLY.fit(&value)?;
            (checked["pid"].as_f64() == Some(f64::from(runtime.pid)) && checked["msgId"].as_str() == Some(id))
                .then_some(checked)
        }
        .await;
        match reply.as_ref().and_then(|r| r["outcome"].as_str()) {
            Some("not-sent") => {
                let r = reply.as_ref().expect("matched Some");
                let code = r["code"].as_str().unwrap_or_default();
                let message = r["message"].as_str().unwrap_or_default();
                let reason = format!("{message} Nothing sent ({code}).");
                self.run(
                    "UPDATE messages SET status='not-sent',status_reason=? WHERE id=? AND status='submitting'",
                    params![reason, id],
                )?;
                Err(SendRefused::new(reason).into())
            }
            Some("submitted") => Ok(self.remote_written(id)?),
            _ => {
                self.run("UPDATE messages SET status='unknown' WHERE id=? AND status='submitting'", [id])?;
                Err(io::Error::other(format!("Send outcome unknown for {id}; inspect status before sending again"))
                    .into())
            }
        }
    }

    /// Applies an exact member receipt delivered through the receiver outbox.
    pub fn apply_exact_receipt(&self, receipt: &ExactReceipt) -> io::Result<usize> {
        if self.0.closing.get()
            || !self.0.owns_receiver.get()
            || receipt.runtime_session_id != self.0.thread_id
            || receipt.pid != f64::from(self.0.host.pid())
            || self.0.proc_start.borrow().as_deref() != Some(receipt.proc_start.as_str())
        {
            return Ok(0);
        }
        let status = if receipt.status == "expired" && receipt.status_detail.as_deref() == Some("refused") {
            "refused"
        } else {
            receipt.status.as_str()
        };
        self.with_db(|db| {
            transaction(db, || {
                let mut applied = 0usize;
                for id in &receipt.msg_ids {
                    applied += db
                        .execute(
                            "UPDATE messages SET status=?,drop_reason=?,status_reason=? \
                             WHERE id=? AND peer_id=? AND peer_address IS NULL AND direction='out' \
                             AND status IN ('submitting','socket-written','unknown','held')",
                            params![status, receipt.drop_reason, receipt.reason, id, receipt.reference],
                        )
                        .map_err(sqlite_err)?;
                }
                Ok(applied)
            })
        })
    }

    async fn send_remote(
        &self,
        runtime: &EngineRuntime,
        target: &RemotePeer,
        text: Option<&str>,
        notify_when_idle: bool,
    ) -> Result<SendResult, SendError> {
        static HOMES: LazyLock<Schema> =
            LazyLock::new(|| Schema::Object(vec![("machineId", Field::Needed(zod::matching("^[a-f0-9]{16}$")))]));
        static RELAY_REPLY: LazyLock<Schema> = LazyLock::new(relay_reply_schema);
        if notify_when_idle {
            return Err(io::Error::other("Idle subscriptions do not work across machines yet.").into());
        }
        let text = text.ok_or_else(|| io::Error::other("A message or notify_when_idle is required"))?;
        let id = random_uuid();
        let (receiver, hops, mode) = self.remote_start(&target.session_id, &id, text).await?;
        let machine_id = engine_request(runtime, "/api/relay/homes", EngineRequest::default())
            .await
            .ok()
            .and_then(|value| HOMES.fit(&value))
            .and_then(|value| value["machineId"].as_str().map(str::to_owned))
            .ok_or_else(|| SendRefused::new("The local ASB engine did not answer. Nothing sent."))?;
        let proxy =
            peers(&self.0.config_dir)?.into_iter().find(|peer| peer.is_relay() && peer.session_id == target.session_id);
        let proxy_address = proxy.as_ref().map(|p| peer_address(&p.messaging_socket_path));
        let proxy_start = proxy.as_ref().and_then(|p| p.proc_start.clone());
        self.run(
            "INSERT INTO messages (id,peer_id,direction,text,status,peer_address,peer_start) \
             VALUES (?,?,'out',?,'submitting',?,?)",
            params![id, target.session_id, text, proxy_address, proxy_start],
        )?;
        let body = json!({
            "machineId": target.machine_id,
            "targetSessionId": target.session_id,
            "sender": { "machineId": machine_id, "sessionId": self.0.thread_id, "name": receiver.name, "mode": mode,
                "agent": self.0.host.remote_agent() },
            "message": { "msgId": id, "text": text, "hopChain": hops }
        });
        let request = EngineRequest { is_post: true, body: Some(&body), timeout: None, signal: None };
        let reply =
            engine_request(runtime, "/api/relay/send", request).await.ok().and_then(|value| RELAY_REPLY.fit(&value));
        if reply.as_ref().is_some_and(|reply| reply["ok"] == true) {
            return Ok(self.remote_written(&id)?);
        }
        let reason_code = reply.as_ref().and_then(|r| r["reason"].as_str()).unwrap_or("unknown");
        if reason_code == "unknown" || reason_code == "target-unavailable" {
            self.run("UPDATE messages SET status='unknown' WHERE id=? AND status='submitting'", [&id])?;
            return Err(io::Error::other(format!(
                "Send outcome unknown for {id}; inspect status before sending again"
            ))
            .into());
        }
        let reason = remote_refusal(reason_code, &target.machine_name);
        self.run(
            "UPDATE messages SET status='not-sent',status_reason=? WHERE id=? AND status='submitting'",
            params![reason, id],
        )?;
        Err(SendRefused::new(reason).into())
    }

    pub(super) async fn control(
        &self,
        peer: &Peer,
        fields: Value,
        can_write: Option<&dyn Fn() -> io::Result<bool>>,
    ) -> Result<bool, SendError> {
        let receiver = self.receiver()?;
        let address = peer_address(&receiver.messaging_socket_path);
        let mode = self.runtime()?.mode;
        self.write_peer(peer, &[control_frame(&address, &mode, fields)], can_write).await
    }

    pub(super) async fn write_peer(
        &self,
        peer: &Peer,
        frames: &[Value],
        can_write: Option<&dyn Fn() -> io::Result<bool>>,
    ) -> Result<bool, SendError> {
        if self.0.owns_receiver.get() {
            return send_frames(&self.0.config_dir, peer, frames, SendOptions { can_write, ..SendOptions::default() })
                .await;
        }
        let receiver = self.receiver()?;
        send_via_receiver(&self.0.config_dir, &receiver, peer, frames).await
    }

    async fn write_bound(&self, binding: &Binding, frames: &[Value]) -> Result<bool, SendError> {
        if self.0.owns_receiver.get() {
            return send_bound(&self.0.config_dir, binding, frames, &|| Ok(!self.0.closing.get())).await;
        }
        let receiver = self.receiver()?;
        send_bound_via_receiver(&self.0.config_dir, &receiver, binding, frames).await
    }
}
