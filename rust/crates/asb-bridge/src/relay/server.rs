//! The relay: its calls from the engine, the forwarding of the frames of its proxy rows, the refresh, and the start and the stop.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io;
use std::pin::pin;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::agy::mailbox::safe_agy_text;
use asb_core::claude::registry::is_phone_name;
use asb_core::js::{self, Lossless};
use asb_core::path::join;
use asb_core::platform::{Env, Platform};
use asb_core::platform_paths::strip_windows_verbatim_path;
use asb_core::process::random_uuid;
use asb_core::program::log_error;
use asb_core::runtime_text::uninterrupted;
use asb_core::safe_file::create_private_dir;
use indexmap::IndexMap;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};

use super::plan::{
    AGY_PHONE_RECEIPT_MS, Home, REVERSE_MS, RemoteAgent, RemoteClaude, RemotePeer, ReverseNeed, proxy_plan,
};
use super::receipts::{
    ExactEntry, ForwardError, ForwardOutcome, StatusFrameData, agy_phone_drop, forward_outcome, receipt_parts,
    refusal_reason_text,
};
use super::rows::{
    DeliverSender, FrameHandler, Row, RowStore, find_sender, live_peers, remove_sockets, remove_stale_rows,
};
use crate::bridge::ENVELOPE_BODY;
use crate::claude_input::{ClaudeNativeOutcome, deliver_claude_native, finish_line, is_claude_target};
use crate::delivery::peer_header;
use crate::host::LocalFuture;
use crate::outbound::{Binding, binding_schema, bound_peer, exact_receipt_schema, request_receiver, send_bound};
use crate::peer::{
    Frame, FrameKind, MAX_LINE_LENGTH, Peer, PeerProcess, SendError, SendOptions, Sender, hop_chain, is_connector_name,
    phone_input_frame, send_frames, sender_mode, serialize_frame, supports_phone_input, user_frame,
};
use crate::platform::private_directory;
use crate::zod::{self, Field, NumberRule, Schema, TextRule, list_of, pattern};

const ENGINE_TIMEOUT: Duration = Duration::from_secs(30);
const STALE_ENGINE_MS: f64 = 30_000.0;

/// One call of the relay to the engine: a path of its relay routes, and the body of a POST.
pub type EngineCall =
    Rc<dyn Fn(&'static str, Option<Lossless>) -> LocalFuture<'static, Result<Lossless, ForwardError>>>;

pub struct RelayConfig {
    /// The folder of the sockets.
    pub relay_dir: String,
    /// The environment of the placeholders.
    pub env: Env,
    /// Windows has no native input into a session.
    pub platform: Platform,
    pub refresh_ms: u64,
    pub engine: EngineCall,
}

// --- Schemas ---

fn home_schema() -> Schema {
    Schema::Object(vec![
        ("path", Field::Needed(Schema::Text(vec![TextRule::AbsolutePath]))),
        ("remoteClaude", Field::Needed(zod::one_of(&["auto", "bridge", "native"]))),
        ("hasRemoteControl", Field::Needed(Schema::Bool)),
    ])
}

fn homes_schema() -> Schema {
    Schema::Object(vec![
        ("machineId", Field::Needed(zod::text())),
        ("machineName", Field::Needed(zod::text())),
        ("homes", Field::Needed(Schema::List(Box::new(home_schema()), None, None))),
    ])
}

fn remote_schema() -> Schema {
    Schema::Object(vec![
        ("machineId", Field::Needed(zod::matching("^[a-f0-9]{16}$"))),
        ("machineName", Field::Needed(Schema::Text(vec![TextRule::Min(1)]))),
        ("online", Field::Needed(Schema::Bool)),
        ("sessionId", Field::Needed(zod::uuid())),
        ("name", Field::Needed(zod::text())),
        ("agent", Field::Needed(zod::one_of(&["claude", "codex", "phone"]))),
        ("status", Field::Needed(zod::text())),
        ("remoteControl", Field::Needed(Schema::Bool)),
    ])
}

fn remote_peers_schema() -> Schema {
    Schema::Object(vec![("peers", Field::Needed(Schema::List(Box::new(remote_schema()), None, None)))])
}

fn sender_schema() -> Schema {
    Schema::Strict(vec![
        ("machineId", Field::Needed(zod::matching("^[a-f0-9]{16}$"))),
        ("sessionId", Field::Needed(zod::uuid())),
        (
            "name",
            Field::Needed(Schema::Text(vec![
                TextRule::Min(1),
                TextRule::Max(128),
                TextRule::Pattern(pattern(r"^[^\x00-\x1f\x7f-\x9f]*$")),
            ])),
        ),
        ("mode", Field::Needed(zod::one_of(&["prompting", "bypass", "unknown"]))),
        ("agent", Field::Needed(zod::one_of(&["claude", "codex", "phone"]))),
    ])
}

fn message_schema() -> Schema {
    Schema::Strict(vec![
        ("msgId", Field::Needed(zod::uuid())),
        ("text", Field::Needed(Schema::Text(vec![TextRule::Min(1), TextRule::Max(MAX_LINE_LENGTH)]))),
        ("hopChain", Field::Needed(Schema::List(Box::new(zod::matching("^[a-f0-9]{24}$")), None, Some(32)))),
    ])
}

fn control_schema() -> Schema {
    Schema::Strict(vec![
        ("action", Field::Needed(zod::literal("peer_message_status"))),
        ("orig_msg_id", Field::Needed(zod::uuid())),
        ("status", Field::Needed(zod::one_of(&["held", "denied", "expired", "delivered", "refused", "dropped"]))),
        ("status_detail", Field::Optional(Schema::Text(vec![TextRule::Max(64)]))),
        ("reason", Field::Optional(Schema::Text(vec![TextRule::Max(1000)]))),
        ("drop_reason", Field::Optional(Schema::Text(vec![TextRule::Max(64)]))),
        ("dropped_msg_ids", Field::Optional(Schema::List(Box::new(zod::uuid()), None, Some(256)))),
    ])
}

fn deliver_schema() -> Schema {
    Schema::Strict(vec![
        ("targetSessionId", Field::Needed(zod::uuid())),
        ("sender", Field::Needed(sender_schema())),
        ("message", Field::Optional(message_schema())),
        ("control", Field::Optional(control_schema())),
    ])
}

fn deliver_bound_schema() -> Schema {
    Schema::Strict(vec![
        ("binding", Field::Needed(binding_schema())),
        ("sender", Field::Needed(sender_schema())),
        ("message", Field::Needed(message_schema())),
        ("phoneInput", Field::Optional(Schema::Text(vec![TextRule::Min(1), TextRule::Max(MAX_LINE_LENGTH)]))),
    ])
}

fn outbox_schema() -> Schema {
    Schema::Strict(vec![
        ("configDir", Field::Needed(Schema::Text(vec![TextRule::AbsolutePath]))),
        ("messagingSocketPath", Field::Needed(Schema::Text(vec![TextRule::Min(1)]))),
        ("request", Field::Needed(Schema::Strict(vec![("exactReceipt", Field::Needed(exact_receipt_schema()))]))),
    ])
}

fn applied_schema() -> Schema {
    Schema::Strict(vec![("applied", Field::Needed(Schema::Number(vec![NumberRule::Int, NumberRule::Min(0.0)])))])
}

#[derive(Clone, Debug, Default)]
struct SelfHomes {
    machine_id: String,
    homes: Vec<Home>,
}

fn parse_homes(value: &Value) -> Option<SelfHomes> {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(homes_schema);
    let checked = SCHEMA.fit(value)?;
    let machine_id = checked["machineId"].as_str()?.to_owned();
    let mut homes = Vec::new();
    for item in list_of(&checked, "homes") {
        homes.push(Home {
            path: item["path"].as_str()?.to_owned(),
            remote_claude: RemoteClaude::from_str_exact(item["remoteClaude"].as_str()?)?,
            has_remote_control: item["hasRemoteControl"] == true,
        });
    }
    Some(SelfHomes { machine_id, homes })
}

fn parse_remote_peers(value: &Value) -> Option<Vec<RemotePeer>> {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(remote_peers_schema);
    let checked = SCHEMA.fit(value)?;
    let mut out = Vec::new();
    for item in list_of(&checked, "peers") {
        let agent = RemoteAgent::from_str_exact(item["agent"].as_str()?)?;
        if agent == RemoteAgent::Phone {
            continue;
        }
        out.push(RemotePeer {
            machine_id: item["machineId"].as_str()?.to_owned(),
            machine_name: item["machineName"].as_str()?.to_owned(),
            online: item["online"] == true,
            session_id: item["sessionId"].as_str()?.to_owned(),
            name: item["name"].as_str()?.to_owned(),
            agent,
            status: item["status"].as_str()?.to_owned(),
            remote_control: item["remoteControl"] == true,
        });
    }
    Some(out)
}

fn parse_deliver_sender(value: &Value) -> Option<DeliverSender> {
    Some(DeliverSender {
        machine_id: value["machineId"].as_str()?.to_owned(),
        session_id: value["sessionId"].as_str()?.to_owned(),
        name: value["name"].as_str()?.to_owned(),
        mode: value["mode"].as_str()?.to_owned(),
        agent: RemoteAgent::from_str_exact(value["agent"].as_str()?)?,
    })
}

fn parse_hop_chain(value: &Value) -> Vec<String> {
    list_of(value, "hopChain").iter().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn agent_of(peer: &Peer) -> &'static str {
    if peer.entrypoint.as_deref() == Some("codex-asb-bridge") { "codex" } else { "claude" }
}

fn extract_status_frame(frame: &Frame) -> Option<StatusFrameData> {
    let text = |key: &str| frame.text(key).map(str::to_owned);
    let dropped = frame.value()["dropped_msg_ids"].as_array();
    Some(StatusFrameData {
        action: text("action")?,
        orig_msg_id: text("orig_msg_id")?,
        status: text("status")?,
        status_detail: text("status_detail"),
        reason: text("reason"),
        drop_reason: text("drop_reason"),
        dropped_msg_ids: dropped.map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
    })
}

fn sanitize_sender_name(name: &str) -> String {
    if name.is_empty() {
        return "Claude Code".to_owned();
    }
    js::utf16_slice(name, 0, Some(128)).replace(char::is_control, " ")
}

fn unwrap_envelope(content: &str) -> String {
    let inner = ENVELOPE_BODY.captures(content).and_then(|found| found.get(1)).map_or(content, |body| body.as_str());
    inner.replace(r"<\/cross-session-message", "</cross-session-message")
}

struct RelayState {
    engine: EngineCall,
    platform: Platform,
    store: Rc<RowStore>,
    self_homes: RefCell<SelfHomes>,
    last_ok_at_ms: Cell<f64>,
    closing: Rc<Cell<bool>>,
    on_frame: RefCell<Option<FrameHandler>>,
}

impl RelayState {
    async fn call_engine(&self, path: &'static str, body: Option<Value>) -> Result<Value, ForwardError> {
        let reply = timeout(ENGINE_TIMEOUT, (self.engine)(path, body.map(Lossless::from))).await;
        Ok(reply.unwrap_or(Err(ForwardError::Other))?.to_value())
    }

    fn frame_handler(&self) -> FrameHandler {
        self.on_frame.borrow().as_ref().cloned().expect("on_frame initialized")
    }

    async fn forward(self: Rc<Self>, row: Rc<RefCell<Row>>, frame: Frame) -> io::Result<()> {
        if frame.kind == FrameKind::PhoneInput {
            return Ok(());
        }
        let (row_key_s, row_home, row_address, row_peer) = {
            let r = row.borrow();
            (r.key.clone(), r.home.clone(), r.address.clone(), r.peer.clone())
        };

        // A Phone reverse row is write-only except for an exact agy drop receipt.
        if row_peer.agent == RemoteAgent::Phone {
            if frame.kind != FrameKind::MessageStatus {
                return Ok(());
            }
            let Some(sf) = extract_status_frame(&frame) else { return Ok(()) };
            if sf.status != "dropped" {
                return Ok(());
            }
            let has_agy =
                self.store.exact_ids.borrow().get(&sf.orig_msg_id).and_then(|e| e.agy_phone_session.as_ref()).is_some();
            if !has_agy {
                return Ok(());
            }
            let Some(from_addr) = frame.text("from") else { return Ok(()) };
            let Some(writer) = find_sender(&row_home, from_addr).await else { return Ok(()) };
            let receipt = {
                let exact = self.store.exact_ids.borrow();
                agy_phone_drop(&sf, &row_key_s, &writer, &exact, js::now_ms() as f64)
            };
            if let Some(rec) = receipt {
                let body = json!({ "machineId": rec.machine_id, "control": rec.control });
                let _ = self.call_engine("/api/relay/receipt", Some(body)).await;
            }
            return Ok(());
        }

        if frame.is_control() && frame.kind != FrameKind::MessageStatus {
            return Ok(());
        }
        let Some(from_addr) = frame.text("from") else { return Ok(()) };
        let Some(sender) = find_sender(&row_home, from_addr).await else { return Ok(()) };
        let own_machine_id = self.self_homes.borrow().machine_id.clone();
        let sender_name = sanitize_sender_name(&sender.name);
        let sender_agent = agent_of(&sender);
        let build_from = |mode: &str| {
            let m = if matches!(mode, "prompting" | "bypass") { mode } else { "unknown" };
            json!({ "machineId": own_machine_id, "sessionId": sender.session_id, "agent": sender_agent,
                "name": sender_name, "mode": m })
        };

        if frame.kind == FrameKind::MessageStatus {
            let Some(sf) = extract_status_frame(&frame) else { return Ok(()) };
            let split = {
                let exact = self.store.exact_ids.borrow();
                receipt_parts(&sf, &row_key_s, &sender, &exact, js::now_ms() as f64)
            };
            let exact_fut = async {
                if let Some(ex) = split.exact {
                    let body = json!({ "machineId": ex.machine_id, "control": ex.control });
                    let _ = self.call_engine("/api/relay/receipt", Some(body)).await;
                }
            };
            let legacy_fut = async {
                if let Some(leg) = split.legacy {
                    let body = json!({ "machineId": row_peer.machine_id, "targetSessionId": row_peer.session_id,
                        "sender": build_from("unknown"), "control": leg });
                    let _ = self.call_engine("/api/relay/send", Some(body)).await;
                }
            };
            tokio::join!(exact_fut, legacy_fut);
            return Ok(());
        }

        if frame.kind != FrameKind::User {
            return Ok(());
        }
        if serialize_frame(frame.value()).is_err() {
            return Ok(());
        }
        let Some(msg_id) = frame.text("msg_id") else { return Ok(()) };
        let Some(content) = frame.content() else { return Ok(()) };
        let mode = sender_mode(content).unwrap_or_else(|| "unknown".into());
        let send_body = json!({
            "machineId": row_peer.machine_id,
            "targetSessionId": row_peer.session_id,
            "sender": build_from(&mode),
            "message": { "msgId": msg_id, "text": unwrap_envelope(content), "hopChain": hop_chain(content) }
        });
        let res = self.call_engine("/api/relay/send", Some(send_body)).await;
        let outcome = forward_outcome(res.as_ref().map_err(|&e| e));
        if outcome == ForwardOutcome::Sent {
            return Ok(());
        }
        if outcome == ForwardOutcome::Unknown {
            log_error(&format!("ASB relay: the send outcome of message {msg_id} is unknown."));
            return Ok(());
        }
        // Read machineName from row.peer AFTER the engine call completes (a tick may have updated it).
        let current_machine_name = row.borrow().peer.machine_name.clone();
        let Some(reason_text) = refusal_reason_text(outcome, &current_machine_name) else {
            return Ok(());
        };
        let refusal = json!({
            "msgV": 1,
            "type": "control",
            "msg_id": random_uuid(),
            "from": row_address,
            "session_id": sender.session_id,
            "action": "peer_message_status",
            "orig_msg_id": msg_id,
            "status": "expired",
            "status_detail": "refused",
            "reason": reason_text
        });
        send_frames(&row_home, &sender, &[refusal], SendOptions::default())
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(())
    }

    fn list_peers(&self) -> Value {
        let homes = self.self_homes.borrow().homes.clone();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for home in &homes {
            for peer in live_peers(&home.path) {
                if peer.is_relay() || !seen.insert(peer.session_id.clone()) {
                    continue;
                }
                let agent = agent_of(&peer);
                let rc = peer.bridge_session_id.as_deref().is_some_and(|s| !s.is_empty());
                out.push(json!({ "sessionId": peer.session_id, "name": peer.name, "agent": agent,
                    "status": peer.status, "remoteControl": rc }));
            }
        }
        json!({ "peers": out })
    }

    async fn handle_deliver(self: &Rc<Self>, body: Option<&Value>) -> Option<Value> {
        static SCHEMA: LazyLock<Schema> = LazyLock::new(deliver_schema);
        let parsed = SCHEMA.fit(body?)?;
        let has_msg = parsed.get("message").is_some();
        let has_ctrl = parsed.get("control").is_some();
        if has_msg == has_ctrl {
            return None;
        }
        let target_session_id = parsed["targetSessionId"].as_str()?;
        let sender = parse_deliver_sender(parsed.get("sender")?)?;
        if sender.agent == RemoteAgent::Phone {
            return None;
        }

        let homes = self.self_homes.borrow().homes.clone();
        let mut found: IndexMap<u32, (String, Peer)> = IndexMap::new();
        for home in &homes {
            for peer in live_peers(&home.path) {
                if peer.session_id == target_session_id && !peer.is_relay() && !found.contains_key(&peer.pid) {
                    found.insert(peer.pid, (home.path.clone(), peer));
                }
            }
        }
        if found.len() != 1 {
            return Some(json!({ "ok": false, "reason": "target-unavailable" }));
        }
        let (home, target) = found.into_iter().next().unwrap().1;

        let reverse = match self.store.reverse_row(&home, &sender, &self.frame_handler()).await {
            Ok(r) => r,
            Err(_) => return Some(json!({ "ok": false, "reason": "target-unavailable" })),
        };
        let (rev_addr, rev_name) = {
            let r = reverse.borrow();
            (r.address.clone(), r.name.clone())
        };

        let frame = if let Some(msg) = parsed.get("message") {
            let msg_id = msg["msgId"].as_str()?;
            let text = msg["text"].as_str()?;
            let hops = parse_hop_chain(msg);
            let s = Sender {
                address: &rev_addr,
                name: &rev_name,
                session_id: &sender.session_id,
                mode: &sender.mode,
                token: None,
            };
            let f = user_frame(&target.session_id, &s, msg_id, text, &hops);
            if serialize_frame(&f).is_err() {
                return Some(json!({ "ok": false, "reason": "too-large" }));
            }
            f
        } else {
            let mut frame = json!({ "msgV": 1, "type": "control", "msg_id": random_uuid(), "from": rev_addr,
                "session_id": target.session_id });
            for (key, value) in parsed["control"].as_object()? {
                frame[key] = value.clone();
            }
            frame
        };

        match send_frames(&home, &target, &[frame], SendOptions::default()).await {
            Ok(_) => Some(json!({ "ok": true, "outcome": "socket-written" })),
            Err(SendError::Refused(_)) => Some(json!({ "ok": false, "reason": "rate-limited" })),
            Err(_) => Some(json!({ "ok": false, "reason": "target-unavailable" })),
        }
    }

    async fn handle_deliver_bound(self: &Rc<Self>, body: Option<&Value>) -> io::Result<Option<Value>> {
        static SCHEMA: LazyLock<Schema> = LazyLock::new(deliver_bound_schema);
        let Some(parsed) = body.and_then(|b| SCHEMA.fit(b)) else { return Ok(None) };
        let Some(binding) = parsed.get("binding").and_then(Binding::from_checked) else { return Ok(None) };
        let Some(sender) = parsed.get("sender").and_then(parse_deliver_sender) else { return Ok(None) };
        let Some(msg) = parsed.get("message") else { return Ok(None) };
        let Some(msg_id) = msg["msgId"].as_str() else { return Ok(None) };
        let Some(msg_text) = msg["text"].as_str() else { return Ok(None) };
        let hops = parse_hop_chain(msg);
        let phone_input = parsed["phoneInput"].as_str();

        if sender.agent == RemoteAgent::Phone && !is_phone_name(&sender.name) && !is_connector_name(&sender.name) {
            return Ok(None);
        }
        let not_sent = |reason: &str| Ok(Some(json!({ "outcome": "not-sent", "reason": reason })));

        let homes = self.self_homes.borrow().homes.clone();
        let home = homes.into_iter().find(|item| {
            uninterrupted(|| std::fs::canonicalize(join(&[&item.path, "sessions"])))
                .is_ok_and(|p| strip_windows_verbatim_path(&p.to_string_lossy()) == binding.registry_home)
        });
        // An error of `bound_peer`, for example for a sessions folder that ASB cannot read, is no proof that nothing went out.
        let target = match home.as_ref() {
            Some(h) => bound_peer(&h.path, &binding)?,
            None => None,
        };
        let (Some(home), Some(target)) = (home, target) else {
            return not_sent("target-changed");
        };

        let claude_target = is_claude_target(target.entrypoint.as_deref());
        if let Some(pi) = phone_input {
            if sender.agent != RemoteAgent::Phone || (!supports_phone_input(&target) && !claude_target) {
                return not_sent("target-unavailable");
            }
            if claude_target {
                let closing = Rc::clone(&self.closing);
                let home_path = home.path.clone();
                let binding_check = binding.clone();
                let recheck: Rc<dyn Fn() -> io::Result<bool>> = Rc::new(move || {
                    if closing.get() || (js::now_ms() as f64) >= binding_check.expires_at_ms {
                        return Ok(false);
                    }
                    Ok(bound_peer(&home_path, &binding_check)?.is_some())
                });
                let native = if self.platform.is_windows() {
                    ClaudeNativeOutcome::Fallback
                } else {
                    deliver_claude_native(target.pid, target.entrypoint.as_deref(), pi.to_owned(), recheck).await?
                };
                if native == ClaudeNativeOutcome::Sent {
                    return Ok(Some(json!({ "outcome": "submitted" })));
                }
                if native == ClaudeNativeOutcome::TargetChanged {
                    return not_sent("target-changed");
                }
                // ASB cannot type into this session, and nothing went out: it gets the text as an unlabeled peer message.
            }
        }

        let reverse = match self.store.reverse_row(&home.path, &sender, &self.frame_handler()).await {
            Ok(r) => r,
            Err(_) => return not_sent("target-unavailable"),
        };
        let (rev_key, rev_addr, rev_name, rev_peer) = {
            let r = reverse.borrow();
            (r.key.clone(), r.address.clone(), r.name.clone(), r.as_peer())
        };

        let agy_phone = target.entrypoint.as_deref() == Some("agy-asb-bridge") && sender.agent == RemoteAgent::Phone;
        if agy_phone {
            let check_text = match phone_input {
                Some(pi) => pi.to_owned(),
                None => format!("{}\n{msg_text}", peer_header(&sender.session_id, Some(&rev_name), None)),
            };
            if !safe_agy_text(&check_text) {
                return not_sent("too-large");
            }
        }

        let frame = if let Some(pi) = phone_input
            && supports_phone_input(&target)
        {
            phone_input_frame(&rev_peer, &target.session_id, msg_id, pi)
        } else {
            let body_text = phone_input.unwrap_or(msg_text);
            let s = Sender {
                address: &rev_addr,
                name: &rev_name,
                session_id: &sender.session_id,
                mode: &sender.mode,
                token: None,
            };
            user_frame(&target.session_id, &s, msg_id, body_text, &hops)
        };
        if serialize_frame(&frame).is_err() {
            return not_sent("too-large");
        }

        let own_machine_id = self.self_homes.borrow().machine_id.clone();
        self.store.keep_exact(
            msg_id.to_owned(),
            ExactEntry {
                row_key: rev_key,
                machine_id: sender.machine_id.clone(),
                pid: binding.pid as u32,
                proc_start: binding.proc_start.clone(),
                messaging_socket_path: binding.messaging_socket_path.clone(),
                at_ms: js::now_ms() as f64,
                agy_phone_session: (agy_phone && sender.machine_id == own_machine_id)
                    .then(|| target.session_id.clone()),
            },
        );

        let closing = Rc::clone(&self.closing);
        let can_write = move || Ok(!closing.get());
        match send_bound(&home.path, &binding, &[frame], &can_write).await {
            Ok(_) => Ok(Some(json!({ "outcome": "submitted" }))),
            Err(SendError::Refused(refused)) => {
                self.store.exact_ids.borrow_mut().shift_remove(msg_id);
                let reason = match refused.code {
                    Some("receiver-stopped") => "relay-unavailable",
                    Some(code) => code,
                    None => "rate-limited",
                };
                not_sent(reason)
            }
            Err(_) => Ok(Some(json!({ "outcome": "unknown" }))),
        }
    }

    async fn handle_outbox(self: &Rc<Self>, body: Option<&Value>) -> Option<Value> {
        static SCHEMA: LazyLock<Schema> = LazyLock::new(outbox_schema);
        static APPLIED: LazyLock<Schema> = LazyLock::new(applied_schema);
        let parsed = SCHEMA.fit(body?)?;
        let config_dir = parsed["configDir"].as_str()?;
        let messaging_socket_path = parsed["messagingSocketPath"].as_str()?;
        let request = parsed.get("request")?;
        let exact = request.get("exactReceipt")?;
        let pid = exact["pid"].as_f64()? as u32;
        let proc_start = exact["procStart"].as_str()?;

        let receiver = PeerProcess { pid, proc_start: Some(proc_start), messaging_socket_path };
        let not_sent_flag = Cell::new(false);
        let unsent = || {
            not_sent_flag.set(true);
            SendError::Failed(io::Error::other("Nothing sent."))
        };
        let reply = match request_receiver(config_dir, &receiver, request, Some(&unsent), true).await {
            Ok(r) => r,
            Err(_) => {
                return Some(json!({ "outcome": if not_sent_flag.get() { "not-sent" } else { "unknown" } }));
            }
        };
        match APPLIED.fit(&reply) {
            Some(valid) => Some(valid),
            None => Some(json!({ "outcome": "unknown" })),
        }
    }

    async fn tick(self: &Rc<Self>) -> io::Result<()> {
        // `Promise.all` fails at the first error instead of waiting 30 s for the other route.
        let refreshed = match tokio::try_join!(
            self.call_engine("/api/relay/homes", None),
            self.call_engine("/api/relay/remote-peers", None),
        ) {
            Ok((h, p)) => {
                // Apply valid `homes` BEFORE validating `remote-peers`!
                if let Some(parsed_homes) = parse_homes(&h) {
                    self.self_homes.replace(parsed_homes);
                    if let Some(parsed_peers) = parse_remote_peers(&p) {
                        self.store.remote.replace(parsed_peers);
                        self.last_ok_at_ms.set(js::now_ms() as f64);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            Err(_) => false,
        };
        if !refreshed {
            if (js::now_ms() as f64) - self.last_ok_at_ms.get() >= STALE_ENGINE_MS {
                let _turn = self.store.queue.lock().await;
                self.store.remove_all_rows().await;
            }
            return Ok(());
        }
        let handler = self.frame_handler();
        let _turn = self.store.queue.lock().await;
        let now = js::now_ms() as f64;
        let mut agy_deadlines: IndexMap<String, f64> = IndexMap::new();
        for entry in self.store.exact_ids.borrow().values() {
            if entry.agy_phone_session.is_some() {
                let until = entry.at_ms + AGY_PHONE_RECEIPT_MS;
                let current = agy_deadlines.get(&entry.row_key).copied().unwrap_or(now);
                if until > current {
                    agy_deadlines.insert(entry.row_key.clone(), until);
                }
            }
        }
        self.store
            .needs
            .borrow_mut()
            .retain(|key, need| now - need.at_ms < REVERSE_MS || agy_deadlines.contains_key(key));
        let reverse: Vec<ReverseNeed> = self
            .store
            .needs
            .borrow()
            .iter()
            .map(|(key, need)| ReverseNeed { agy_phone_until: agy_deadlines.get(key).copied(), ..need.clone() })
            .collect();
        let homes = self.self_homes.borrow().homes.clone();
        let remote = self.store.remote.borrow().clone();
        let plan = proxy_plan(&homes, &remote, &reverse, now);
        self.store.apply(plan, &handler).await;
        Ok(())
    }
}

/// The message relay of one start: the queue of a stopped one stays closed. It needs a `LocalSet` of its own, whose end ends its tasks.
pub struct Relay {
    state: Rc<RelayState>,
    refresh: Duration,
    stopped: Notify,
    removal: RefCell<Option<LocalFuture<'static, ()>>>,
}

impl Relay {
    /// Makes the folder ready, reads the Claude homes, and removes what a killed relay left. The first rows come in `run`.
    pub async fn start(config: RelayConfig) -> io::Result<Self> {
        let RelayConfig { relay_dir, mut env, platform, refresh_ms, engine } = config;
        env.shift_remove("ASB_SOURCE_TOKEN");
        create_private_dir(&relay_dir)?;
        let real_path = uninterrupted(|| std::fs::canonicalize(&relay_dir))?;
        let directory = strip_windows_verbatim_path(&real_path.to_string_lossy());
        private_directory(&directory, Platform::CURRENT)?;
        remove_sockets(&directory)?;

        let closing = Rc::new(Cell::new(false));
        let state = Rc::new(RelayState {
            engine,
            platform,
            store: Rc::new(RowStore::new(directory, Platform::CURRENT, env, Rc::clone(&closing))),
            self_homes: RefCell::default(),
            last_ok_at_ms: Cell::new(js::now_ms() as f64),
            closing,
            on_frame: RefCell::new(None),
        });
        let homes = state.call_engine("/api/relay/homes", None).await.ok().as_ref().and_then(parse_homes);
        let homes = homes.ok_or_else(|| io::Error::other("The engine gave no list of Claude homes."))?;
        for home in &homes.homes {
            remove_stale_rows(&home.path, Platform::CURRENT).await;
        }
        state.self_homes.replace(homes);

        let st_weak = Rc::downgrade(&state);
        state.on_frame.replace(Some(Rc::new(move |row, frame| {
            if let Some(st) = st_weak.upgrade() {
                spawn_local(async move {
                    if st.forward(row, frame).await.is_err() {
                        log_error("ASB relay: cannot forward a frame.");
                    }
                });
            }
        })));
        let refresh = Duration::from_millis(refresh_ms);
        Ok(Self { state, refresh, stopped: Notify::new(), removal: RefCell::default() })
    }

    /// Keeps the rows until `stop`, and then removes them and the sockets.
    pub async fn run(&self) {
        let ticks = async {
            loop {
                if self.state.tick().await.is_err() {
                    log_error("ASB relay: cannot update the proxy rows.");
                }
                sleep(self.refresh).await;
            }
        };
        let mut ticks = pin!(ticks);
        tokio::select! {
            biased;
            () = self.stopped.notified() => {}
            () = &mut ticks => {}
        }
        if let Some(removal) = self.removal.take() {
            // A tick that changes the rows now must end first: the removal waits for its place in the queue.
            tokio::select! {
                biased;
                () = removal => {}
                () = &mut ticks => {}
            }
        }
        finish_line().await;
        if let Err(error) = remove_sockets(&self.state.store.relay_dir) {
            log_error(&format!("ASB relay: cannot remove the sockets: {error}"));
        }
    }

    /// `run` ends soon. From this call on, a message gets no answer that needs a row.
    pub fn stop(&self) {
        if !self.state.closing.replace(true) {
            self.removal.replace(Some(self.state.store.begin_last_removal()));
            self.stopped.notify_one();
        }
    }

    /// One call of the engine. `None`: refused before any write. An error is no proof that nothing went out.
    pub async fn call(&self, path: &str, body: Option<&Lossless>) -> io::Result<Option<Lossless>> {
        let body = body.map(Lossless::to_value);
        let reply = match path {
            "/peers" => Some(self.state.list_peers()),
            "/deliver" => self.state.handle_deliver(body.as_ref()).await,
            "/deliver-bound" => self.state.handle_deliver_bound(body.as_ref()).await?,
            "/outbox" => self.state.handle_outbox(body.as_ref()).await,
            _ => None,
        };
        Ok(reply.map(Lossless::from))
    }
}
