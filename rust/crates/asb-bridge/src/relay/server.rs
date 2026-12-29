//! Relay HTTP server, engine client, forwarding, delivery routes, refresh loop, and lifecycle (`bridge/src/relay.ts`).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::agy::mailbox::safe_agy_text;
use asb_core::claude::registry::is_phone_name;
use asb_core::js::{self, Lossless, Units};
use asb_core::path::{is_absolute, join};
use asb_core::platform::{Env, Platform, current_env, env_text};
use asb_core::platform_paths::strip_windows_verbatim_path;
use asb_core::process::{random_hex, random_uuid};
use asb_core::program::{log, log_error};
use asb_core::runtime_text::{bun, uninterrupted};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinHandle, spawn_local};
use tokio::time::{sleep, timeout};
use url::Url;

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
use crate::bridge::{ENVELOPE_BODY, object};
use crate::claude_input::{ClaudeNativeOutcome, deliver_claude_native, is_claude_target};
use crate::delivery::peer_header;
use crate::engine_client::{EngineRequest, EngineRuntime, exchange};
use crate::mcp::StdinReader;
use crate::outbound::{Binding, binding_schema, bound_peer, exact_receipt_schema, request_receiver, send_bound};
use crate::peer::{
    Frame, FrameKind, MAX_LINE_LENGTH, Peer, PeerProcess, SendError, SendOptions, Sender, hop_chain, is_connector_name,
    phone_input_frame, send_frames, sender_mode, serialize_frame, supports_phone_input, user_frame,
};
use crate::platform::private_directory;
use crate::zod::{self, Field, NumberRule, Schema, TextRule, list_of, number_of, pattern, text_of, units_of};

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024 + 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const ENGINE_TIMEOUT: Duration = Duration::from_secs(30);
const STALE_ENGINE_MS: f64 = 30_000.0;

/// Runtime configuration for [`run_relay`].
pub struct RelayConfig {
    pub env: Env,
    pub platform: Platform,
    pub refresh_ms: u64,
}

// --- Schemas (exact strict rules of bridge/src/relay.ts:17-50) ---

fn home_schema() -> Schema {
    Schema::Object(vec![
        ("path", Field::Needed(Schema::Text(vec![TextRule::Refine(is_absolute)]))),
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
        ("configDir", Field::Needed(Schema::Text(vec![TextRule::Refine(is_absolute)]))),
        ("messagingSocketPath", Field::Needed(Schema::Text(vec![TextRule::Min(1)]))),
        ("request", Field::Needed(Schema::Strict(vec![("exactReceipt", Field::Needed(exact_receipt_schema()))]))),
    ])
}

fn applied_schema() -> Schema {
    Schema::Strict(vec![("applied", Field::Needed(Schema::Number(vec![NumberRule::Int, NumberRule::Min(0.0)])))])
}

#[derive(Clone, Debug)]
struct SelfHomes {
    machine_id: String,
    homes: Vec<Home>,
}

fn parse_homes(value: &Lossless) -> Option<SelfHomes> {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(homes_schema);
    let checked = SCHEMA.fit(value)?;
    let machine_id = text_of(&checked, "machineId")?;
    let mut homes = Vec::new();
    for item in list_of(&checked, "homes") {
        let path = text_of(item, "path")?;
        let rc = RemoteClaude::from_str_exact(&text_of(item, "remoteClaude")?)?;
        let has_rc = item.get("hasRemoteControl") == Some(&Lossless::Bool(true));
        homes.push(Home { path, remote_claude: rc, has_remote_control: has_rc });
    }
    Some(SelfHomes { machine_id, homes })
}

fn parse_remote_peers(value: &Lossless) -> Option<Vec<RemotePeer>> {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(remote_peers_schema);
    let checked = SCHEMA.fit(value)?;
    let mut out = Vec::new();
    for item in list_of(&checked, "peers") {
        let agent = RemoteAgent::from_str_exact(&text_of(item, "agent")?)?;
        if agent == RemoteAgent::Phone {
            continue;
        }
        out.push(RemotePeer {
            machine_id: text_of(item, "machineId")?,
            machine_name: units_of(item, "machineName")?.clone(),
            online: item.get("online") == Some(&Lossless::Bool(true)),
            session_id: text_of(item, "sessionId")?,
            name: units_of(item, "name")?.clone(),
            agent,
            status: units_of(item, "status")?.clone(),
            remote_control: item.get("remoteControl") == Some(&Lossless::Bool(true)),
        });
    }
    Some(out)
}

fn parse_deliver_sender(value: &Lossless) -> Option<DeliverSender> {
    Some(DeliverSender {
        machine_id: text_of(value, "machineId")?,
        session_id: text_of(value, "sessionId")?,
        name: units_of(value, "name")?.clone(),
        mode: text_of(value, "mode")?,
        agent: RemoteAgent::from_str_exact(&text_of(value, "agent")?)?,
    })
}

fn parse_hop_chain(value: &Lossless) -> Vec<String> {
    list_of(value, "hopChain")
        .iter()
        .filter_map(|v| match v {
            Lossless::String(u) => Some(u.to_string_lossy()),
            _ => None,
        })
        .collect()
}

fn agent_of(peer: &Peer) -> &'static str {
    if peer.entrypoint.as_deref() == Some("codex-asb-bridge") { "codex" } else { "claude" }
}

// --- Direct loopback engine client (D-05: no proxy variables, reuses `engine_client::exchange`) ---

/// Calls one loopback engine route directly (never through a proxy, D-05) with one total deadline (`BRR-121`).
pub async fn engine_call(
    engine_port: u16,
    source_token: &str,
    path: &str,
    body: Option<&Lossless>,
    timeout_dur: Duration,
) -> Result<Lossless, ForwardError> {
    let runtime = EngineRuntime { pid: 0, port: engine_port, source_token: source_token.to_owned() };
    let request = EngineRequest { is_post: body.is_some(), body, timeout: None, signal: None };
    let reply = match timeout(timeout_dur, exchange(&runtime, path, &request)).await {
        Ok(Ok(ok)) => ok,
        Ok(Err(err)) if err.kind() == io::ErrorKind::ConnectionRefused => return Err(ForwardError::ConnectionRefused),
        Ok(Err(_)) | Err(_) => return Err(ForwardError::Other),
    };
    let (status, bytes) = reply;
    if !(200..300).contains(&status) {
        return Err(ForwardError::HttpStatus(status));
    }
    let text = String::from_utf8_lossy(&bytes);
    js::read_lossless(&text).map_err(|_| ForwardError::Other)
}

// --- Constant-time comparison and HTTP/1.1 Server (BRR-110..115) ---

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Parses a request target with WHATWG `URL` (`url::Url`), matching `new URL(request.url).pathname` in Bun 1.4.2.
fn request_pathname(host: &str, target: &str) -> Option<String> {
    let parsed = if target.starts_with("http://") || target.starts_with("https://") {
        Url::parse(target).ok()?
    } else {
        Url::parse(&format!("http://{host}{target}")).ok()?
    };
    Some(parsed.path().to_owned())
}

fn extract_status_frame(frame: &Frame) -> Option<StatusFrameData> {
    let action = frame.text("action")?;
    let orig_msg_id = frame.text("orig_msg_id")?;
    let status = frame.text("status")?;
    let dropped_msg_ids = match frame.value().get("dropped_msg_ids") {
        Some(Lossless::Array(items)) => Some(
            items
                .iter()
                .filter_map(|v| match v {
                    Lossless::String(u) => Some(u.to_string_lossy()),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    };
    Some(StatusFrameData {
        action,
        orig_msg_id,
        status,
        status_detail: frame.units("status_detail").cloned(),
        reason: frame.units("reason").cloned(),
        drop_reason: frame.units("drop_reason").cloned(),
        dropped_msg_ids,
    })
}

fn sanitize_sender_name(name: &Units) -> Units {
    let slice = name.as_slice();
    let len = slice.len().min(128);
    if len == 0 {
        return Units::from("Claude Code");
    }
    let out: Vec<u16> = slice[..len]
        .iter()
        .map(|&u| if u <= 0x1f || (0x7f..=0x9f).contains(&u) { u16::from(b' ') } else { u })
        .collect();
    Units::from(out)
}

fn unwrap_envelope(content: &Units) -> Units {
    let text = content.to_string_lossy();
    let inner = if let Some(caps) = ENVELOPE_BODY.captures(&text) {
        let m = caps.get(1).expect("group 1");
        let prefix_u16 = text[..m.start()].encode_utf16().count();
        let suffix_u16 = text[m.end()..].encode_utf16().count();
        let slice = content.as_slice();
        if prefix_u16 + suffix_u16 <= slice.len() {
            Units::from(slice[prefix_u16..slice.len() - suffix_u16].to_vec())
        } else {
            content.clone()
        }
    } else {
        content.clone()
    };
    inner.replace_all(r"<\/cross-session-message", "</cross-session-message")
}

struct RelayState {
    engine_port: u16,
    source_token: String,
    platform: Platform,
    store: Rc<RowStore>,
    self_homes: RefCell<SelfHomes>,
    last_ok_at_ms: Cell<f64>,
    closing: Rc<Cell<bool>>,
    on_frame: RefCell<Option<FrameHandler>>,
}

impl RelayState {
    async fn call_engine(&self, path: &str, body: Option<&Lossless>) -> Result<Lossless, ForwardError> {
        engine_call(self.engine_port, &self.source_token, path, body, ENGINE_TIMEOUT).await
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

        // A Phone reverse row is write-only except for an exact agy drop receipt (BRR-188..191).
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
            let Some(writer) = find_sender(&row_home, &from_addr).await else { return Ok(()) };
            let receipt = {
                let exact = self.store.exact_ids.borrow();
                agy_phone_drop(&sf, &row_key_s, &writer, &exact, js::now_ms() as f64)
            };
            if let Some(rec) = receipt {
                let body =
                    object([("machineId", Units::from(rec.machine_id.as_str()).into()), ("control", rec.control)]);
                let _ = self.call_engine("/api/relay/receipt", Some(&body)).await;
            }
            return Ok(());
        }

        if frame.is_control() && frame.kind != FrameKind::MessageStatus {
            return Ok(());
        }
        let Some(from_addr) = frame.text("from") else { return Ok(()) };
        let Some(sender) = find_sender(&row_home, &from_addr).await else { return Ok(()) };
        let own_machine_id = self.self_homes.borrow().machine_id.clone();
        let sender_name = sanitize_sender_name(&sender.name);
        let sender_agent = agent_of(&sender);
        let build_from = |mode: &str| {
            let m = if matches!(mode, "prompting" | "bypass") { mode } else { "unknown" };
            object([
                ("machineId", Units::from(own_machine_id.as_str()).into()),
                ("sessionId", Units::from(sender.session_id.as_str()).into()),
                ("agent", Units::from(sender_agent).into()),
                ("name", sender_name.clone().into()),
                ("mode", Units::from(m).into()),
            ])
        };

        if frame.kind == FrameKind::MessageStatus {
            let Some(sf) = extract_status_frame(&frame) else { return Ok(()) };
            let split = {
                let exact = self.store.exact_ids.borrow();
                receipt_parts(&sf, &row_key_s, &sender, &exact, js::now_ms() as f64)
            };
            let exact_fut = async {
                if let Some(ex) = split.exact {
                    let body =
                        object([("machineId", Units::from(ex.machine_id.as_str()).into()), ("control", ex.control)]);
                    let _ = self.call_engine("/api/relay/receipt", Some(&body)).await;
                }
            };
            let legacy_fut = async {
                if let Some(leg) = split.legacy {
                    let body = object([
                        ("machineId", Units::from(row_peer.machine_id.as_str()).into()),
                        ("targetSessionId", Units::from(row_peer.session_id.as_str()).into()),
                        ("sender", build_from("unknown")),
                        ("control", leg),
                    ]);
                    let _ = self.call_engine("/api/relay/send", Some(&body)).await;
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
        let content_lossy = content.to_string_lossy();
        let mode = sender_mode(&content_lossy).unwrap_or_else(|| "unknown".into());
        let hops: Vec<Lossless> =
            hop_chain(&content_lossy).into_iter().map(|h| Units::from(h.as_str()).into()).collect();
        let text = unwrap_envelope(content);
        let send_body = object([
            ("machineId", Units::from(row_peer.machine_id.as_str()).into()),
            ("targetSessionId", Units::from(row_peer.session_id.as_str()).into()),
            ("sender", build_from(&mode)),
            (
                "message",
                object([
                    ("msgId", Units::from(msg_id.as_str()).into()),
                    ("text", text.into()),
                    ("hopChain", Lossless::Array(hops)),
                ]),
            ),
        ]);
        let res = self.call_engine("/api/relay/send", Some(&send_body)).await;
        let outcome = forward_outcome(res.as_ref().map_err(|&e| e));
        if outcome == ForwardOutcome::Sent {
            return Ok(());
        }
        if outcome == ForwardOutcome::Unknown {
            log_error(&format!("ASB relay: the send outcome of message {msg_id} is unknown."));
            return Ok(());
        }
        // Read machineName from row.peer AFTER the engine call completes (a tick may have updated it).
        let current_machine_name = row.borrow().peer.machine_name.to_string_lossy();
        let Some(reason_text) = refusal_reason_text(outcome, &current_machine_name) else {
            return Ok(());
        };
        let refusal = object([
            ("msgV", Lossless::Number(1.0)),
            ("type", Units::from("control").into()),
            ("msg_id", Units::from(random_uuid().as_str()).into()),
            ("from", Units::from(row_address.as_str()).into()),
            ("session_id", Units::from(sender.session_id.as_str()).into()),
            ("action", Units::from("peer_message_status").into()),
            ("orig_msg_id", Units::from(msg_id.as_str()).into()),
            ("status", Units::from("expired").into()),
            ("status_detail", Units::from("refused").into()),
            ("reason", Units::from(reason_text.as_str()).into()),
        ]);
        send_frames(&row_home, &sender, &[refusal], SendOptions::default())
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(())
    }

    fn list_peers(&self) -> Lossless {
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
                out.push(object([
                    ("sessionId", Units::from(peer.session_id.as_str()).into()),
                    ("name", peer.name.into()),
                    ("agent", Units::from(agent).into()),
                    ("status", peer.status.into()),
                    ("remoteControl", Lossless::Bool(rc)),
                ]));
            }
        }
        object([("peers", Lossless::Array(out))])
    }

    async fn handle_deliver(self: &Rc<Self>, body: Option<&Lossless>) -> Option<Lossless> {
        static SCHEMA: LazyLock<Schema> = LazyLock::new(deliver_schema);
        let parsed = SCHEMA.fit(body?)?;
        let has_msg = parsed.get("message").is_some();
        let has_ctrl = parsed.get("control").is_some();
        if has_msg == has_ctrl {
            return None;
        }
        let target_session_id = text_of(&parsed, "targetSessionId")?;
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
            return Some(json!({ "ok": false, "reason": "target-unavailable" }).into());
        }
        let (home, target) = found.into_iter().next().unwrap().1;

        let reverse = match self.store.reverse_row(&home, &sender, &self.frame_handler()).await {
            Ok(r) => r,
            Err(_) => return Some(json!({ "ok": false, "reason": "target-unavailable" }).into()),
        };
        let (rev_addr, rev_name) = {
            let r = reverse.borrow();
            (r.address.clone(), r.name.clone())
        };

        let frame = if let Some(msg) = parsed.get("message") {
            let msg_id = text_of(msg, "msgId")?;
            let text = units_of(msg, "text")?;
            let hops = parse_hop_chain(msg);
            let s = Sender {
                address: &rev_addr,
                name: &rev_name,
                session_id: &sender.session_id,
                mode: &sender.mode,
                token: None,
            };
            let f = user_frame(&target.session_id, &s, &msg_id, text, &hops);
            if serialize_frame(&f).is_err() {
                return Some(json!({ "ok": false, "reason": "too-large" }).into());
            }
            f
        } else {
            let ctrl = parsed.get("control")?;
            let mut map = IndexMap::new();
            map.insert(Units::from("msgV"), Lossless::Number(1.0));
            map.insert(Units::from("type"), Units::from("control").into());
            map.insert(Units::from("msg_id"), Units::from(random_uuid().as_str()).into());
            map.insert(Units::from("from"), Units::from(rev_addr.as_str()).into());
            map.insert(Units::from("session_id"), Units::from(target.session_id.as_str()).into());
            if let Lossless::Object(c_map) = ctrl {
                for (k, v) in c_map {
                    map.insert(k.clone(), v.clone());
                }
            }
            Lossless::Object(map)
        };

        match send_frames(&home, &target, &[frame], SendOptions::default()).await {
            Ok(_) => Some(json!({ "ok": true, "outcome": "socket-written" }).into()),
            Err(SendError::Refused(_)) => Some(json!({ "ok": false, "reason": "rate-limited" }).into()),
            Err(_) => Some(json!({ "ok": false, "reason": "target-unavailable" }).into()),
        }
    }

    async fn handle_deliver_bound(self: &Rc<Self>, body: Option<&Lossless>) -> io::Result<Option<Lossless>> {
        static SCHEMA: LazyLock<Schema> = LazyLock::new(deliver_bound_schema);
        let Some(parsed) = body.and_then(|b| SCHEMA.fit(b)) else { return Ok(None) };
        let Some(binding) = parsed.get("binding").and_then(Binding::from_checked) else { return Ok(None) };
        let Some(sender) = parsed.get("sender").and_then(parse_deliver_sender) else { return Ok(None) };
        let Some(msg) = parsed.get("message") else { return Ok(None) };
        let Some(msg_id) = text_of(msg, "msgId") else { return Ok(None) };
        let Some(msg_text) = units_of(msg, "text").cloned() else { return Ok(None) };
        let hops = parse_hop_chain(msg);
        let phone_input = units_of(&parsed, "phoneInput").cloned();

        if sender.agent == RemoteAgent::Phone {
            let sname = sender.name.to_string_lossy();
            if !is_phone_name(&sname) && !is_connector_name(&sname) {
                return Ok(None);
            }
        }
        let not_sent = |reason: &str| Ok(Some(json!({ "outcome": "not-sent", "reason": reason }).into()));

        let homes = self.self_homes.borrow().homes.clone();
        let home = homes.into_iter().find(|item| {
            uninterrupted(|| std::fs::canonicalize(join(&[&item.path, "sessions"])))
                .is_ok_and(|p| strip_windows_verbatim_path(&p.to_string_lossy()) == binding.registry_home)
        });
        // Propagate `bound_peer` errors (e.g. unreadable sessions folder) as HTTP 500, matching 1.26.0.
        let target = match home.as_ref() {
            Some(h) => bound_peer(&h.path, &binding)?,
            None => None,
        };
        let (Some(home), Some(target)) = (home, target) else {
            return not_sent("target-changed");
        };

        let claude_target = is_claude_target(target.entrypoint.as_deref());
        if let Some(ref pi) = phone_input {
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
                    deliver_claude_native(target.pid, target.entrypoint.as_deref(), pi.clone(), recheck).await?
                };
                if native == ClaudeNativeOutcome::Sent {
                    return Ok(Some(json!({ "outcome": "submitted" }).into()));
                }
                if native == ClaudeNativeOutcome::TargetChanged {
                    return not_sent("target-changed");
                }
                if !self.platform.is_windows() {
                    return not_sent("native-unavailable");
                }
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
            let check_text = match &phone_input {
                Some(pi) => pi.to_string_lossy(),
                None => {
                    let rev_name_u = Units::from(rev_name.as_str());
                    format!(
                        "{}\n{}",
                        peer_header(&sender.session_id, Some(&rev_name_u), None),
                        msg_text.to_string_lossy()
                    )
                }
            };
            if !safe_agy_text(&check_text) {
                return not_sent("too-large");
            }
        }

        let frame = if let Some(ref pi) = phone_input
            && supports_phone_input(&target)
        {
            phone_input_frame(&rev_peer, &target.session_id, &msg_id, pi)
        } else {
            let body_text = phone_input.as_ref().unwrap_or(&msg_text);
            let s = Sender {
                address: &rev_addr,
                name: &rev_name,
                session_id: &sender.session_id,
                mode: &sender.mode,
                token: None,
            };
            user_frame(&target.session_id, &s, &msg_id, body_text, &hops)
        };
        if serialize_frame(&frame).is_err() {
            return not_sent("too-large");
        }

        let own_machine_id = self.self_homes.borrow().machine_id.clone();
        self.store.keep_exact(
            msg_id.clone(),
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
            Ok(_) => Ok(Some(json!({ "outcome": "submitted" }).into())),
            Err(SendError::Refused(refused)) => {
                self.store.exact_ids.borrow_mut().shift_remove(&msg_id);
                let reason = match refused.code {
                    Some("receiver-stopped") => "relay-unavailable",
                    Some(code) => code,
                    None => "rate-limited",
                };
                not_sent(reason)
            }
            Err(_) => Ok(Some(json!({ "outcome": "unknown" }).into())),
        }
    }

    async fn handle_outbox(self: &Rc<Self>, body: Option<&Lossless>) -> Option<Lossless> {
        static SCHEMA: LazyLock<Schema> = LazyLock::new(outbox_schema);
        static APPLIED: LazyLock<Schema> = LazyLock::new(applied_schema);
        let parsed = SCHEMA.fit(body?)?;
        let config_dir = text_of(&parsed, "configDir")?;
        let messaging_socket_path = text_of(&parsed, "messagingSocketPath")?;
        let request = parsed.get("request")?;
        let exact = request.get("exactReceipt")?;
        let pid = number_of(exact, "pid")? as u32;
        let proc_start = text_of(exact, "procStart")?;

        let receiver =
            PeerProcess { pid, proc_start: Some(proc_start.as_str()), messaging_socket_path: &messaging_socket_path };
        let not_sent_flag = Cell::new(false);
        let unsent = || {
            not_sent_flag.set(true);
            SendError::Failed(io::Error::other("Nothing sent."))
        };
        let reply = match request_receiver(&config_dir, &receiver, request, Some(&unsent), true).await {
            Ok(r) => r,
            Err(_) => {
                return Some(json!({ "outcome": if not_sent_flag.get() { "not-sent" } else { "unknown" } }).into());
            }
        };
        match APPLIED.fit(&reply) {
            Some(valid) => Some(valid),
            None => Some(json!({ "outcome": "unknown" }).into()),
        }
    }

    async fn tick(self: &Rc<Self>) -> io::Result<()> {
        // `Promise.all` fails at the first error instead of waiting 30 s for the other route.
        let refreshed = match tokio::try_join!(
            self.call_engine("/api/relay/homes", None),
            self.call_engine("/api/relay/remote-peers", None),
        ) {
            Ok((h, p)) => {
                // BRR-363: apply valid `homes` BEFORE validating `remote-peers`!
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

// --- Minimal HTTP/1.1 Server matching Bun 1.4.2 Relay Behavior (BRR-110..115) ---

fn json_http_response(status: u16, reason: &str, body: &str, close: bool) -> Vec<u8> {
    let conn = if close { "Connection: close\r\n" } else { "" };
    format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json;charset=utf-8\r\ncontent-length: {}\r\n{conn}\r\n{body}",
        body.len()
    )
    .into_bytes()
}

enum BodyRead {
    Complete(Vec<u8>),
    TooLarge,
    Eof,
}

async fn read_chunked_body(stream: &mut TcpStream, buf: &mut Vec<u8>, limit: usize) -> BodyRead {
    let mut out = Vec::new();
    loop {
        let line_end = loop {
            if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            if buf.len() > 8192 {
                return BodyRead::Eof;
            }
            let mut tmp = [0u8; 4096];
            match stream.read(&mut tmp).await {
                Ok(0) | Err(_) => return BodyRead::Eof,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        };
        let size_line = String::from_utf8_lossy(&buf[..line_end]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            return BodyRead::Eof;
        };
        buf.drain(..line_end + 2);
        if chunk_len == 0 {
            loop {
                if buf.starts_with(b"\r\n") {
                    buf.drain(..2);
                    return BodyRead::Complete(out);
                }
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    buf.drain(..pos + 4);
                    return BodyRead::Complete(out);
                }
                let mut tmp = [0u8; 4096];
                match stream.read(&mut tmp).await {
                    Ok(0) | Err(_) => return BodyRead::Eof,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            }
        }
        if out.len().saturating_add(chunk_len) > limit {
            return BodyRead::TooLarge;
        }
        let need = chunk_len + 2;
        while buf.len() < need {
            let mut tmp = [0u8; 8192];
            match stream.read(&mut tmp).await {
                Ok(0) | Err(_) => return BodyRead::Eof,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        }
        out.extend_from_slice(&buf[..chunk_len]);
        buf.drain(..need);
    }
}

async fn read_fixed_body(stream: &mut TcpStream, buf: &mut Vec<u8>, len: usize) -> BodyRead {
    while buf.len() < len {
        let mut tmp = [0u8; 16 * 1024];
        match stream.read(&mut tmp).await {
            Ok(0) | Err(_) => return BodyRead::Eof,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    }
    let body = buf.drain(..len).collect();
    BodyRead::Complete(body)
}

async fn serve_connection(
    mut stream: TcpStream,
    state: Rc<RelayState>,
    expected_auth: Rc<Vec<u8>>,
    expected_host: Rc<String>,
) {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    loop {
        let head_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if buf.len() > MAX_HEADER_BYTES {
                return;
            }
            let mut tmp = [0u8; 4096];
            match stream.read(&mut tmp).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        };

        let mut headers_storage = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut headers_storage);
        let Ok(httparse::Status::Complete(_)) = req.parse(&buf[..head_end]) else {
            return;
        };
        let method = req.method.unwrap_or("").to_owned();
        let target = req.path.unwrap_or("/").to_owned();
        let version = req.version.unwrap_or(1);

        let mut auth: Option<Vec<u8>> = None;
        let mut host: Option<String> = None;
        let mut content_length: Option<usize> = None;
        let mut chunked = false;
        let mut conn_close = version == 0;

        for h in req.headers.iter() {
            if h.name.eq_ignore_ascii_case("authorization") {
                auth = Some(h.value.to_vec());
            } else if h.name.eq_ignore_ascii_case("host") {
                host = Some(String::from_utf8_lossy(h.value).into_owned());
            } else if h.name.eq_ignore_ascii_case("content-length") {
                if let Ok(s) = std::str::from_utf8(h.value)
                    && let Ok(n) = s.trim().parse::<usize>()
                {
                    content_length = Some(n);
                }
            } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
                if String::from_utf8_lossy(h.value).to_ascii_lowercase().contains("chunked") {
                    chunked = true;
                }
            } else if h.name.eq_ignore_ascii_case("connection") {
                let v = String::from_utf8_lossy(h.value).to_ascii_lowercase();
                if v.contains("close") {
                    conn_close = true;
                } else if v.contains("keep-alive") {
                    conn_close = false;
                }
            }
        }
        buf.drain(..head_end);

        // BRR-111: Content-Length > 2 MiB + 1 KiB replies 413 Request Entity Too Large BEFORE token check and closes.
        if !chunked && content_length.is_some_and(|n| n > MAX_BODY_BYTES) {
            let _ = stream.write_all(b"HTTP/1.1 413 Request Entity Too Large\r\nConnection: close\r\n\r\n").await;
            let _ = stream.shutdown().await;
            return;
        }

        // BRR-112: Constant-time Bearer token check + exact Host check before path or chunked body read.
        let auth_ok = auth.as_deref().is_some_and(|given| constant_time_eq(given, &expected_auth));
        let host_ok = host.as_deref() == Some(expected_host.as_str());
        if !auth_ok || !host_ok {
            if chunked {
                conn_close = true;
            } else if !conn_close
                && let Some(len) = content_length
                && !matches!(read_fixed_body(&mut stream, &mut buf, len).await, BodyRead::Complete(_))
            {
                conn_close = true;
            }
            let resp = json_http_response(401, "Unauthorized", r#"{"error":"Unauthorized."}"#, conn_close);
            if stream.write_all(&resp).await.is_err() || conn_close {
                let _ = stream.shutdown().await;
                return;
            }
            continue;
        }

        let pathname = request_pathname(expected_host.as_str(), &target).unwrap_or_default();
        let is_post_route = method == "POST" && matches!(pathname.as_str(), "/deliver" | "/deliver-bound" | "/outbox");

        let raw_body = if chunked {
            match read_chunked_body(&mut stream, &mut buf, MAX_BODY_BYTES).await {
                BodyRead::Complete(b) => b,
                BodyRead::TooLarge if is_post_route => {
                    let _ = stream.write_all(b"HTTP/1.1 413 Payload Too Large\r\nConnection: close\r\n\r\n").await;
                    let _ = stream.shutdown().await;
                    return;
                }
                _ => return,
            }
        } else if let Some(len) = content_length {
            match read_fixed_body(&mut stream, &mut buf, len).await {
                BodyRead::Complete(b) => b,
                _ => return,
            }
        } else {
            Vec::new()
        };

        let (status, reason, body_str) = match (method.as_str(), pathname.as_str()) {
            ("GET", "/peers") => (200, "OK", js::stringify_lossless(&state.list_peers())),
            ("POST", "/deliver") => {
                let parsed = js::read_lossless(&String::from_utf8_lossy(&raw_body)).ok();
                match state.handle_deliver(parsed.as_ref()).await {
                    Some(reply) => (200, "OK", js::stringify_lossless(&reply)),
                    None => (400, "Bad Request", r#"{"error":"Invalid relay request."}"#.to_owned()),
                }
            }
            ("POST", "/deliver-bound") => {
                let parsed = js::read_lossless(&String::from_utf8_lossy(&raw_body)).ok();
                match state.handle_deliver_bound(parsed.as_ref()).await {
                    Ok(Some(reply)) => (200, "OK", js::stringify_lossless(&reply)),
                    Ok(None) => (400, "Bad Request", r#"{"error":"Invalid relay request."}"#.to_owned()),
                    Err(_) => {
                        let resp =
                            b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp).await;
                        let _ = stream.shutdown().await;
                        return;
                    }
                }
            }
            ("POST", "/outbox") => {
                let parsed = js::read_lossless(&String::from_utf8_lossy(&raw_body)).ok();
                match state.handle_outbox(parsed.as_ref()).await {
                    Some(reply) => (200, "OK", js::stringify_lossless(&reply)),
                    None => (400, "Bad Request", r#"{"error":"Invalid relay request."}"#.to_owned()),
                }
            }
            _ => (404, "Not Found", r#"{"error":"Not found."}"#.to_owned()),
        };

        let resp = json_http_response(status, reason, &body_str, conn_close);
        if stream.write_all(&resp).await.is_err() || conn_close {
            let _ = stream.shutdown().await;
            return;
        }
    }
}

/// Installs relay signal handlers: first SIGTERM/SIGINT runs `on_stop`; later signals do nothing (C-01 point 2, BRR-106).
fn install_relay_signals(on_stop: Rc<dyn Fn()>) -> Vec<AbortHandle> {
    let mut handles = Vec::new();
    #[cfg(unix)]
    {
        for kind in [tokio::signal::unix::SignalKind::terminate(), tokio::signal::unix::SignalKind::interrupt()] {
            if let Ok(mut sig) = tokio::signal::unix::signal(kind) {
                let stop = Rc::clone(&on_stop);
                let handle = spawn_local(async move {
                    while sig.recv().await.is_some() {
                        stop();
                    }
                })
                .abort_handle();
                handles.push(handle);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let stop = Rc::clone(&on_stop);
        let handle = spawn_local(async move {
            loop {
                if tokio::signal::ctrl_c().await.is_ok() {
                    stop();
                } else {
                    break;
                }
            }
        })
        .abort_handle();
        handles.push(handle);
    }
    handles
}

fn parse_engine_url(url: &str) -> Option<u16> {
    static RE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^http://127\.0\.0\.1:([1-9][0-9]{0,4})$"));
    let caps = RE.captures(url)?;
    let port: u32 = caps[1].parse().ok()?;
    (1..=65_535).contains(&port).then_some(port as u16)
}

fn is_valid_source_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Runs the ASB relay process over an arbitrary stdin reader (for EOF shutdown) and returns its exit code.
pub async fn run_relay<R>(config: RelayConfig, mut stdin: R) -> i32
where
    R: AsyncRead + Unpin + 'static,
{
    let engine_url = env_text(&config.env, "ASB_ENGINE_URL").to_owned();
    let source_token = env_text(&config.env, "ASB_SOURCE_TOKEN").to_owned();
    let relay_dir = env_text(&config.env, "ASB_RELAY_DIR").to_owned();

    let Some(engine_port) = parse_engine_url(&engine_url) else {
        log_error("ASB relay: ASB_ENGINE_URL, ASB_SOURCE_TOKEN, and ASB_RELAY_DIR are not valid.");
        return 2;
    };
    if !is_valid_source_token(&source_token) || !is_absolute(&relay_dir) {
        log_error("ASB relay: ASB_ENGINE_URL, ASB_SOURCE_TOKEN, and ASB_RELAY_DIR are not valid.");
        return 2;
    }

    let mut placeholder_env = config.env.clone();
    placeholder_env.shift_remove("ASB_SOURCE_TOKEN");

    // Startup sequence before the first stdout line: any error logs `ASB relay: cannot start.` and exits 1 (BRR-098..101).
    let startup = async {
        bun::create_private_dir(&relay_dir)?;
        let real_path = uninterrupted(|| std::fs::canonicalize(&relay_dir))?;
        let directory = strip_windows_verbatim_path(&real_path.to_string_lossy());
        private_directory(&directory, Platform::CURRENT)?;
        remove_sockets(&directory)?;

        let homes_raw = engine_call(engine_port, &source_token, "/api/relay/homes", None, ENGINE_TIMEOUT)
            .await
            .map_err(|_| io::Error::other("homes failed"))?;
        let self_homes = parse_homes(&homes_raw).ok_or_else(|| io::Error::other("invalid homes"))?;
        for home in &self_homes.homes {
            remove_stale_rows(&home.path, Platform::CURRENT).await;
        }
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?;
        let port = listener.local_addr()?.port();
        Ok::<_, io::Error>((directory, self_homes, listener, port))
    };

    let (directory, self_homes, listener, port) = match startup.await {
        Ok(ok) => ok,
        Err(_) => {
            log_error("ASB relay: cannot start.");
            return 1;
        }
    };

    let closing = Rc::new(Cell::new(false));
    let state = Rc::new(RelayState {
        engine_port,
        source_token,
        platform: config.platform,
        store: Rc::new(RowStore::new(directory.clone(), Platform::CURRENT, placeholder_env, Rc::clone(&closing))),
        self_homes: RefCell::new(self_homes),
        last_ok_at_ms: Cell::new(js::now_ms() as f64),
        closing: Rc::clone(&closing),
        on_frame: RefCell::new(None),
    });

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

    let token = random_hex(32);
    let expected_auth = Rc::new(format!("Bearer {token}").into_bytes());
    let expected_host = Rc::new(format!("127.0.0.1:{port}"));

    let conn_handles: Rc<RefCell<Vec<AbortHandle>>> = Rc::new(RefCell::new(Vec::new()));
    let accept_handle = spawn_local({
        let st = Rc::clone(&state);
        let auth = Rc::clone(&expected_auth);
        let host = Rc::clone(&expected_host);
        let conns = Rc::clone(&conn_handles);
        async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let st_c = Rc::clone(&st);
                        let auth_c = Rc::clone(&auth);
                        let host_c = Rc::clone(&host);
                        let h = spawn_local(serve_connection(stream, st_c, auth_c, host_c)).abort_handle();
                        let mut list = conns.borrow_mut();
                        list.retain(|x| !x.is_finished());
                        list.push(h);
                    }
                    // Continue after transient accept errors (EMFILE, ECONNABORTED), matching sockets.rs.
                    Err(_) => sleep(Duration::from_millis(50)).await,
                }
            }
        }
    });

    let stop_notify = Rc::new(Notify::new());
    let removal = Rc::new(RefCell::new(None));
    let trigger_stop: Rc<dyn Fn()> = Rc::new({
        let st = Rc::clone(&state);
        let n = Rc::clone(&stop_notify);
        let removal = Rc::clone(&removal);
        move || {
            if !st.closing.replace(true) {
                removal.replace(Some(st.store.begin_last_removal()));
                n.notify_waiters();
            }
        }
    });

    let signal_handles = install_relay_signals(Rc::clone(&trigger_stop));
    let stdin_handle = spawn_local({
        let stop = Rc::clone(&trigger_stop);
        async move {
            let mut sink = [0u8; 256];
            while matches!(stdin.read(&mut sink).await, Ok(n) if n > 0) {}
            stop();
        }
    });

    // First and only stdout line (BRR-104).
    log(&format!("{{\"port\":{port},\"token\":\"{token}\"}}"));

    let refresh_dur = Duration::from_millis(config.refresh_ms);
    let loop_handle: JoinHandle<()> = spawn_local({
        let st = Rc::clone(&state);
        let c = Rc::clone(&closing);
        let n = Rc::clone(&stop_notify);
        async move {
            loop {
                if st.tick().await.is_err() {
                    log_error("ASB relay: cannot update the proxy rows.");
                }
                if c.get() {
                    break;
                }
                tokio::select! {
                    biased;
                    () = n.notified() => break,
                    () = sleep(refresh_dur) => {}
                }
                if c.get() {
                    break;
                }
            }
        }
    });

    // Wait for SIGTERM, SIGINT, or stdin EOF.
    if !closing.get() {
        stop_notify.notified().await;
    }

    // Stop timer, wait for any in-flight row change, remove all rows in the queue, remove sockets, stop server (BRR-106, BRR-362).
    let removal = removal.take();
    if let Some(removal) = removal {
        removal.await;
    }
    loop_handle.abort();
    let exit_code = match remove_sockets(&directory) {
        Ok(()) => 0,
        Err(err) => {
            log_error(&err.to_string());
            1
        }
    };
    accept_handle.abort();
    for h in conn_handles.borrow_mut().drain(..) {
        h.abort();
    }
    stdin_handle.abort();
    for h in signal_handles {
        h.abort();
    }
    exit_code
}

/// `asb bridge-process relay`: gives the exit code. As in relay.ts, the program ends without waiting for a reader thread.
pub async fn run_relay_cli() -> i32 {
    let config = RelayConfig { env: current_env(), platform: Platform::CURRENT, refresh_ms: 5_000 };
    run_relay(config, StdinReader::spawn()).await
}
