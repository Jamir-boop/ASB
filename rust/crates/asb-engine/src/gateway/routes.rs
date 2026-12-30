//! The routes of the phones: the allowlist, the checks of the queries and bodies, and the handler of each request.

use std::rc::Rc;

use asb_core::chat::page::valid_chat_cursor;
use asb_core::js::{self, Lossless, Units};
use asb_core::limits::{DRAWER_DURATIONS_MS, MUTE_DURATIONS_MS, is_connector_device};
use asb_core::local_http::DEFAULT_BODY_LIMIT;
use asb_core::phone_files::{FILE_IN_FLIGHT, MAX_FILE_BYTES};
use asb_core::process::random_hex;
use asb_core::uri::encode_component;
use asb_core::usage::buckets::Period;
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::timeout;
use url::form_urlencoded::Serializer;

use super::proxy::{Exchange, Forward, ReplyForm};
use super::settings::{MAX_NAME_POINTS, has_fields, text_of};
use super::{
    AddressKind, CANNOT_SAVE, Device, Gateway, MAX_DEVICES, NOT_PAIRED, PHONE_API_VERSION, Right, SEEN_SAVE_MS,
    Settings, is_allowed_remote, random_bytes, read_file_body,
};
use crate::http::{BytesError, Request, RequestUrl, Response};

pub(super) const NO_ROUTE: &str = "Route is not available.";
const TEXT_REPLY_LIMIT: usize = 2 * 1024 * 1024;
const OLDER_READS: usize = 120;
const OLDER_READS_WINDOW_MS: i64 = 60_000;
const MAX_CONCURRENT_UPLOADS: usize = 4;

pub(super) type Query = [(String, String)];

fn get<'a>(query: &'a Query, name: &str) -> Option<&'a str> {
    query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

fn has_double_name(query: &Query) -> bool {
    query.iter().enumerate().any(|(index, (name, _))| query[..index].iter().any(|(other, _)| other == name))
}

/// The periods of the activity routes.
pub(super) fn activity_period(name: &str) -> Option<Period> {
    Period::from_name(name).filter(|period| *period != Period::Days91)
}

/// The message routes take only these.
fn is_message_period(period: Period) -> bool {
    matches!(period, Period::Hours24 | Period::Days7 | Period::Days30)
}

/// `/^[1-9][0-9]{0,digits - 1}$/` and at most `largest`
fn is_count(value: &str, largest: u32) -> bool {
    !value.starts_with('0')
        && (1..=3).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse().is_ok_and(|number: u32| number <= largest)
}

/// `/^(0|[1-9][0-9]{0,15})$/`
pub(super) fn is_time(value: &str) -> bool {
    value == "0"
        || (!value.starts_with('0')
            && (1..=16).contains(&value.len())
            && value.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The one query name for which the baseline has no check and throws: `a,b`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadQueryName;

/// The query of the PC thread route, rebuilt from checked values only; `None` for any other query.
pub fn thread_query(query: &Query) -> Result<Option<String>, BadQueryName> {
    let mut selector: Vec<&str> = query
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| !["period", "from", "to", "limit"].contains(name))
        .collect();
    selector.sort_unstable();
    if has_double_name(query) || !["a,b", "seat", "status", "all"].contains(&&*selector.join(",")) {
        return Ok(None);
    }
    for (name, value) in query {
        let is_valid = match name.as_str() {
            "period" => activity_period(value).is_some_and(is_message_period),
            "a" | "b" | "seat" => {
                (1..=512).contains(&js::utf16_len(value))
                    && !value.contains(|char| matches!(char, '\0'..='\x1f' | '\x7f'))
            }
            "status" => matches!(&**value, "written" | "held" | "not-sent" | "unknown"),
            "all" => value == "1",
            "from" | "to" => is_time(value),
            "limit" => is_count(value, 200),
            _ => return Err(BadQueryName),
        };
        if !is_valid {
            return Ok(None);
        }
    }
    Ok(Some(Serializer::new(String::new()).extend_pairs(query).finish()))
}

/// The chat query with its question mark, rebuilt from its checked keys only; empty for no query, and `None` for a bad one.
pub fn chat_query(query: &Query) -> Option<String> {
    if has_double_name(query) || query.iter().any(|(name, _)| !matches!(&**name, "limit" | "tools" | "before")) {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(limit) = get(query, "limit") {
        is_count(limit, 30).then_some(())?;
        parts.push(format!("limit={limit}"));
    }
    // `tools` is only the exact value 1.
    if let Some(tools) = get(query, "tools") {
        (tools == "1").then_some(())?;
        parts.push("tools=1".into());
    }
    if let Some(before) = get(query, "before") {
        valid_chat_cursor(before).then_some(())?;
        parts.push(format!("before={}", encode_component(before)));
    }
    Some(if parts.is_empty() { String::new() } else { format!("?{}", parts.join("&")) })
}

/// The shape of an answer body (a question's answers, or an approval's decision with an optional deny note); the engine checks it against the open
/// record.
pub fn is_valid_answer(value: &Lossless) -> bool {
    let is_request_id = |id: &Units| {
        let id = id.to_string_lossy();
        id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    };
    if !text_of(value.get("requestId")).is_some_and(is_request_id) {
        return false;
    }
    if has_fields(value, &["requestId", "answers"]) {
        return matches!(value.get("answers"), Some(Lossless::Array(answers))
            if (1..=4).contains(&answers.len()) && answers.iter().all(is_valid_selection));
    }
    let decision = text_of(value.get("decision")).map(Units::to_string_lossy);
    if has_fields(value, &["requestId", "decision"]) {
        return matches!(decision.as_deref(), Some("allow" | "allow_always" | "deny"));
    }
    let is_control = |char| matches!(char, '\0'..='\x08' | '\x0b'..='\x1f' | '\x7f');
    has_fields(value, &["requestId", "decision", "note"])
        && decision.as_deref() == Some("deny")
        && text_of(value.get("note"))
            .is_some_and(|note| (1..=500).contains(&note.len()) && !note.to_string_lossy().contains(is_control))
}

fn is_valid_selection(item: &Lossless) -> bool {
    let is_label = |label: &Lossless| text_of(Some(label)).is_some_and(|label| (1..=200).contains(&label.len()));
    (has_fields(item, &["selected"])
        || (has_fields(item, &["selected", "other"]) && text_of(item.get("other")).is_some()))
        && matches!(item.get("selected"), Some(Lossless::Array(labels)) if labels.len() <= 8 && labels.iter().all(is_label))
}

/// The switches that add routes to the allowlist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenRoutes {
    pub send_text: bool,
    pub answer: bool,
    pub message: bool,
}

/// The actions of `/phone/v1/threads/<id>/<action>`.
const ACTIONS: [&str; 14] = [
    "open",
    "mark-read",
    "mark-unread",
    "pin",
    "unpin",
    "move-pin",
    "discard-result",
    "keep-result",
    "drawer-in",
    "drawer-out",
    "mute",
    "unmute",
    "answer",
    "message",
];

/// A route that a phone can use. A thread ID is the text of the path, with its percent escapes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneRoute {
    Pair,
    Hello,
    Inbox,
    Dashboard,
    Unread,
    Files,
    Messages,
    Usage,
    Thread,
    Chat { thread: String },
    Action { thread: String, action: &'static str },
}

impl PhoneRoute {
    pub fn method(&self) -> &'static str {
        match self {
            Self::Pair | Self::Unread | Self::Files | Self::Action { .. } => "POST",
            _ => "GET",
        }
    }
}

/// The allowlist. PC device settings, including `/api/phone/devices/<id>/permissions`, are not on it.
pub fn phone_route(path: &str, open: OpenRoutes) -> Option<PhoneRoute> {
    let path = path.strip_prefix("/phone/v1/")?;
    Some(match path {
        "pair" => PhoneRoute::Pair,
        "hello" => PhoneRoute::Hello,
        "connector/inbox" => PhoneRoute::Inbox,
        "dashboard" => PhoneRoute::Dashboard,
        "settings/unread" => PhoneRoute::Unread,
        // The file uploads exist only while a message can be sent.
        "files" if open.message => PhoneRoute::Files,
        "activity/messages" => PhoneRoute::Messages,
        "activity/usage" => PhoneRoute::Usage,
        // The thread and the chat of one session read message text, so the PC owner must turn that on.
        "activity/thread" if open.send_text => PhoneRoute::Thread,
        _ => {
            let (thread, action) = path.strip_prefix("threads/")?.split_once('/')?;
            if !(1..=512).contains(&js::utf16_len(thread)) {
                return None;
            }
            let thread = thread.to_owned();
            if action == "chat" {
                return open.send_text.then_some(PhoneRoute::Chat { thread });
            }
            let action = ACTIONS.into_iter().find(|own| *own == action)?;
            let is_open = match action {
                "answer" => open.answer,
                "message" => open.message,
                _ => true,
            };
            return is_open.then_some(PhoneRoute::Action { thread, action });
        }
    })
}

/// The device of a request.
#[derive(Clone, Debug)]
pub(super) struct Caller {
    pub id: String,
    pub name: Units,
    /// `None` for a phone that another machine of the group paired.
    paired: Option<Rc<Device>>,
}

/// Why a body could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BodyFault {
    TooSlow,
    TooLarge,
    /// The client left.
    Gone,
}

impl Exchange {
    /// The `catch` of the handlers: a client that left gets no refusal, and it does not count for the throttle.
    pub(super) fn refuse_if_open(self, status: u16, message: &str) {
        if !self.response.is_closed() {
            self.refuse(status, message);
        }
    }

    pub(super) fn refuse_body(self, fault: BodyFault) {
        match fault {
            BodyFault::TooSlow => self.refuse_if_open(408, "Request timed out."),
            BodyFault::TooLarge => self.refuse_if_open(413, "Request body too large."),
            BodyFault::Gone => self.response.destroy(),
        }
    }
}

/// `JSON.parse(body.toString('utf8'))`; `None` for a body that is no JSON.
pub(super) fn json_of(body: &[u8]) -> Option<Lossless> {
    js::parse_lossless(&String::from_utf8_lossy(body)).ok()
}

/// Compares in a time that does not depend on the place of the first difference.
fn is_equal(left: &[u8], right: &[u8]) -> bool {
    let difference = left.iter().zip(right).fold(0, |all, (a, b)| std::hint::black_box(all | (a ^ b)));
    left.len() == right.len() && difference == 0
}

/// `/^Bearer ([A-Za-z0-9_-]{43})$/`
fn bearer_token(header: &str) -> Option<&str> {
    let is_token_byte = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    header.strip_prefix("Bearer ").filter(|token| token.len() == 43 && token.bytes().all(is_token_byte))
}

/// The hash of a token as `phone.json` has it.
fn token_hash(token: &str) -> String {
    Sha256::digest(token).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The name of a new phone: trimmed, with no control characters, and at most 64 characters.
fn device_name(name: &Units) -> Units {
    let name = name.trim();
    let text = name.to_string_lossy();
    let mut at = 0;
    let points = text.chars().filter_map(|char| {
        let start = at;
        at += char.len_utf16();
        (!char.is_control()).then_some((start, char))
    });
    // Two halves of an emoji with only control characters between them become one character, so the last cut comes after this.
    let units = points.take(2 * MAX_NAME_POINTS).flat_map(|(start, char)| {
        // Each lone surrogate shows as this character, so its unit comes from a compare.
        let is_lone = |unit: &u16| {
            char == char::REPLACEMENT_CHARACTER
                && name.slice(start as isize, Some(start as isize + 1)) == Units::from(vec![*unit])
        };
        let lone = (0xd800..=0xdfff).find(is_lone);
        lone.map_or_else(|| char.encode_utf16(&mut [0; 2]).to_vec(), |unit| vec![unit])
    });
    let name = Units::from(units.collect::<Vec<u16>>());
    let length: usize = name.to_string_lossy().chars().take(MAX_NAME_POINTS).map(char::len_utf16).sum();
    if name.is_empty() { Units::from("Phone") } else { name.slice(0, Some(length as isize)) }
}

impl Gateway {
    /// `handle`: each request of a listener. Its task goes on when the listener closes, so it looks for that after each wait.
    pub(super) async fn handle(self, mut request: Request, response: Response, generation: u64, kind: AddressKind) {
        let address = request.peer.address.ip().to_string();
        if !is_allowed_remote(&address, kind) {
            return response.destroy();
        }
        let mut exchange = Exchange::new(self.clone(), address, &request, response);
        if self.is_throttled(&exchange.address) {
            return exchange.refuse(429, "Too many failed attempts. Wait one minute.");
        }
        let Some(url) = RequestUrl::parse(&request.target, "https://asb") else {
            return exchange.refuse(400, "Invalid request URL.");
        };
        exchange.is_pairing = url.path == "/phone/v1/pair";
        if let Some((peer, route)) = self.peer_route(&url.path) {
            return self.handle_peer(peer, route, request, url.query, exchange, generation).await;
        }
        let open = OpenRoutes {
            send_text: self.state().settings.send_text,
            answer: self.answer_ready(),
            message: self.message_ready(),
        };
        let route = phone_route(&url.path, open).filter(|_| self.state().settings.enabled);
        let Some(route) = route else { return exchange.refuse(404, NO_ROUTE) };
        if request.method != route.method() {
            return exchange.refuse_method(route.method());
        }
        if route == PhoneRoute::Pair {
            if exchange.is_over(generation) {
                return exchange.response.destroy();
            }
            return match self.read_body(&mut request, DEFAULT_BODY_LIMIT).await {
                Ok(body) => self.pair(exchange, json_of(&body), generation).await,
                Err(fault) => exchange.refuse_body(fault),
            };
        }
        let token = request.header("authorization").as_deref().and_then(bearer_token).map(token_hash);
        let Some(caller) = self.caller(token).await else { return exchange.refuse(401, NOT_PAIRED) };
        if route == PhoneRoute::Inbox && is_connector_device(&caller.name.to_string_lossy()) {
            return exchange.refuse(403, "This device cannot read AI account inbox counts.");
        }
        if exchange.is_over(generation) {
            return exchange.response.destroy();
        }
        if self.is_removed(&caller) {
            return exchange.refuse(401, NOT_PAIRED);
        }
        if route == PhoneRoute::Files {
            return self.upload(exchange, &mut request, &caller).await;
        }
        let mut body = None;
        if route.method() == "POST" {
            match self.read_body(&mut request, DEFAULT_BODY_LIMIT).await {
                Ok(bytes) => body = Some(bytes),
                Err(fault) => return exchange.refuse_body(fault),
            }
            if self.is_removed(&caller) {
                return exchange.refuse(401, NOT_PAIRED);
            }
        }
        match self.forward_of(&route, &url.query, body, &caller) {
            Ok(Step::Hello) => drop(exchange.json(200, &self.hello(&caller).into())),
            Ok(Step::Forward(path, body, form)) => {
                let limit = self.options().proxy_limit;
                let forward = Forward { method: route.method(), path, body, form, headers: Vec::new(), limit };
                if let Err((exchange, _)) = exchange.forward(&caller, forward).await {
                    exchange.refuse_if_open(500, CANNOT_SAVE);
                }
            }
            Err((status, message)) => exchange.refuse(status, message),
        }
    }

    pub(super) async fn read_body(&self, request: &mut Request, limit: usize) -> Result<Vec<u8>, BodyFault> {
        // Node.js gives also a complete body at a later turn, so a step that is next in the queue comes first.
        crate::tasks::next_turn().await;
        match timeout(self.options().json_body_limit, request.body.bytes(limit)).await {
            Ok(Ok(body)) => Ok(body),
            Ok(Err(BytesError::TooLarge)) => Err(BodyFault::TooLarge),
            Ok(Err(BytesError::Aborted)) => Err(BodyFault::Gone),
            Err(_) => Err(BodyFault::TooSlow),
        }
    }

    /// The token check, in the queue: a phone of this machine, and then one of the group.
    async fn caller(&self, token_hash: Option<String>) -> Option<Caller> {
        let gateway = self.clone();
        self.queued(async move {
            let token_hash = token_hash?;
            let is_own = |hash: &str| is_equal(token_hash.as_bytes(), hash.as_bytes());
            let found = gateway.state().settings.devices.iter().find(|item| is_own(&item.token_sha256)).cloned();
            let Some(device) = found else {
                // A phone paired on another group member; its last-seen time is not saved here.
                let shared = gateway.peer()?.phones().into_iter().find(|item| is_own(&item.token_hash))?;
                return Some(Caller { id: shared.device_id, name: shared.name, paired: None });
            };
            let now = gateway.now();
            device.last_seen_at_ms.set(now);
            let unsaved = {
                let mut state = gateway.state_mut();
                state.is_dirty = true;
                let saved_at = state.seen_saved_at.get(&device.id).copied().unwrap_or(0);
                (now - saved_at >= SEEN_SAVE_MS).then(|| {
                    state.seen_saved_at.insert(device.id.clone(), now);
                    state.settings.clone()
                })
            };
            if let Some(settings) = unsaved
                && gateway.save(settings).await.is_err()
            {
                gateway.state_mut().error = CANNOT_SAVE.into();
            }
            Some(Caller { id: device.id.clone(), name: device.name.clone(), paired: Some(device) })
        })
        .await
    }

    /// A revoke removes the saved permissions. A request that already authenticated must not fall back to the default flags.
    fn is_removed(&self, caller: &Caller) -> bool {
        let state = self.state();
        let is_paired = |device: &Rc<Device>| state.settings.devices.iter().any(|own| Rc::ptr_eq(own, device));
        caller.paired.as_ref().is_some_and(|device| !is_paired(device))
    }

    async fn pair(&self, exchange: Exchange, value: Option<Lossless>, generation: u64) {
        let value = value.filter(|value| has_fields(value, &["code", "deviceName"]));
        let field = |name| value.as_ref().and_then(|value| text_of(value.get(name))).cloned();
        let (Some(code), Some(name)) = (field("code"), field("deviceName")) else {
            return exchange.refuse(400, "Invalid pairing request.");
        };
        let gateway = self.clone();
        let step = async move {
            if exchange.is_over(generation) {
                exchange.response.destroy();
                return None;
            }
            // It also ends a code that is too old.
            gateway.pairing_expires_at_ms();
            let is_valid = {
                let pairing = &mut gateway.state_mut().pairing;
                let is_valid = pairing
                    .as_ref()
                    .is_some_and(|pairing| is_equal(code.to_string_lossy().as_bytes(), pairing.code.as_bytes()));
                if !is_valid {
                    pairing.take_if(|pairing| {
                        pairing.failures += 1;
                        pairing.failures >= 8
                    });
                }
                is_valid
            };
            if !is_valid {
                exchange.refuse(403, "This pairing code is not valid. Make a new one in ASB.");
                return None;
            }
            let mut next: Settings = gateway.state().settings.clone();
            if next.devices.len() >= MAX_DEVICES {
                exchange.refuse(409, "Remove a paired phone in ASB first.");
                return None;
            }
            let token = BASE64_URL_SAFE_NO_PAD.encode(random_bytes::<32>());
            let mut id = random_hex(6);
            while next.device(&id).is_some() {
                id = random_hex(6);
            }
            let device = Rc::new(Device::new(id, device_name(&name), token_hash(&token), gateway.now()));
            next.devices.push(device.clone());
            if gateway.save(next).await.is_err() {
                exchange.refuse_if_open(500, CANNOT_SAVE);
                return None;
            }
            gateway.state_mut().pairing = None;
            let options = gateway.options();
            let reply = json!({
                "deviceId": device.id, "token": token, "serverName": options.host_name,
                "asbVersion": options.asb_version, "api": PHONE_API_VERSION,
            });
            exchange.json(200, &reply.into());
            Some(device)
        };
        // After the queue: the hook can call `devices`.
        if let Some(device) = self.queued(step).await {
            self.options().events.phone_paired(device).await;
        }
    }

    fn hello(&self, caller: &Caller) -> Value {
        let can = |right| self.device_denial(&caller.id, right).is_none();
        let listening: Vec<Value> = self.listening().iter().map(super::Listening::to_json).collect();
        let engines = self.peer().map(|peer| peer.engines()).unwrap_or_default();
        let state = self.state();
        let (port, machine_id) = (state.settings.port, state.fingerprint.get(..16).unwrap_or_default());
        let engines: Vec<Value> = engines
            .iter()
            .map(|engine| {
                let mut value = engine.to_json();
                if engine.machine_id == machine_id {
                    value["port"] = port.into();
                    value["addresses"] = listening.clone().into();
                }
                value
            })
            .collect();
        json!({
            "api": PHONE_API_VERSION, "asbVersion": self.options().asb_version, "deviceId": caller.id,
            "serverName": self.options().host_name, "addresses": listening, "port": port, "machineId": machine_id,
            "engines": engines, "sendText": state.settings.send_text,
            "answer": self.answer_ready() && can(Right::Answer), "approve": self.approve_ready() && can(Right::Approve),
            "message": self.message_ready() && can(Right::Message), "chatTools": true,
            "files": self.files_ready() && can(Right::Message),
        })
    }

    async fn upload(&self, exchange: Exchange, request: &mut Request, caller: &Caller) {
        if !self.files_ready() {
            return exchange.refuse(404, NO_ROUTE);
        }
        if let Some(denied) = self.device_denial(&caller.id, Right::Message) {
            return exchange.refuse(403, denied);
        }
        let Some(_upload) = self.begin_upload(&caller.id) else {
            return exchange.refuse_with(vec![("connection", "close".into())], 409, FILE_IN_FLIGHT);
        };
        let file = match read_file_body(request, self.options().upload_limit, MAX_FILE_BYTES).await {
            Ok(file) => file,
            Err(refusal) => return exchange.refuse(refusal.status, refusal.message),
        };
        if self.is_removed(caller) {
            return exchange.refuse(401, NOT_PAIRED);
        }
        // Only the file name goes on (plus internal device headers); the content type of the phone is never trusted.
        let headers = vec![
            ("content-type", "application/octet-stream".into()),
            ("content-length", file.data.len().to_string()),
            ("x-asb-file-name", file.raw_name),
        ];
        let forward = Forward {
            method: "POST",
            path: "/api/files".into(),
            body: Some(file.data),
            form: ReplyForm::AsItIs,
            headers,
            limit: self.options().file_proxy_limit,
        };
        if let Err((exchange, _)) = exchange.forward(caller, forward).await {
            exchange.refuse_if_open(500, CANNOT_SAVE);
        }
    }

    /// Marks one concurrent upload for a device (up to `MAX_CONCURRENT_UPLOADS`); `None` when full.
    pub(super) fn begin_upload(&self, id: &str) -> Option<UploadMark> {
        let mut state = self.state_mut();
        let count = state.uploading.entry(id.to_owned()).or_insert(0);
        if *count >= MAX_CONCURRENT_UPLOADS {
            return None;
        }
        *count += 1;
        Some(UploadMark { gateway: self.clone(), id: id.to_owned() })
    }

    /// What a route does after its checks. A switch can go off while the phone waits for its token check, so they count again here.
    fn forward_of(&self, route: &PhoneRoute, query: &Query, body: Option<Vec<u8>>, caller: &Caller) -> Checked {
        const INVALID_QUERY: (u16, &str) = (400, "Invalid query.");
        const CLOSED: (u16, &str) = (404, NO_ROUTE);
        let send_text = self.state().settings.send_text;
        Ok(match route {
            PhoneRoute::Hello => Step::Hello,
            PhoneRoute::Chat { thread } => {
                // A row of a member needs this home's phone access too.
                if !send_text || (thread.starts_with("m:") && !self.send_text_ready()) {
                    return Err(CLOSED);
                }
                let own = chat_query(query).ok_or(INVALID_QUERY)?;
                if get(query, "before").is_some() && !self.count_older_read(&caller.id) {
                    return Err((429, "Too many chat requests. Try again in a minute."));
                }
                let form = ReplyForm::GzipAtMost(TEXT_REPLY_LIMIT);
                Step::Forward(format!("/api/threads/{thread}/chat{own}"), None, form)
            }
            PhoneRoute::Thread => {
                if !send_text {
                    return Err(CLOSED);
                }
                let own = thread_query(query).map_err(|_| (500, CANNOT_SAVE))?.ok_or(INVALID_QUERY)?;
                Step::Forward(format!("/api/activity/thread?{own}"), None, ReplyForm::AtMost(TEXT_REPLY_LIMIT))
            }
            // Only a valid period goes on; every other query value stays here.
            PhoneRoute::Messages | PhoneRoute::Usage => {
                let is_usage = *route == PhoneRoute::Usage;
                let period = get(query, "period").unwrap_or(if is_usage { "30d" } else { "7d" });
                let period = activity_period(period).filter(|period| is_usage || is_message_period(*period));
                let period = period.ok_or((400, "Invalid period."))?.name();
                let path = if is_usage {
                    format!("/api/activity/usage?period={period}")
                } else {
                    format!("/api/activity/messages?period={period}&text=0")
                };
                Step::Forward(path, None, ReplyForm::Gzip)
            }
            PhoneRoute::Inbox => Step::Forward("/api/connector/inbox".into(), None, ReplyForm::AsItIs),
            PhoneRoute::Dashboard => {
                // Only with the text switch on does the dashboard carry the question text of a waiting Claude session.
                let own = [
                    (get(query, "force") == Some("1")).then_some("force=1"),
                    send_text.then_some("text=1"),
                    (get(query, "archived") == Some("1")).then_some("archived=1"),
                ];
                let own: Vec<&str> = own.into_iter().flatten().collect();
                let mark = if own.is_empty() { "" } else { "?" };
                Step::Forward(format!("/api/dashboard{mark}{}", own.join("&")), None, ReplyForm::Gzip)
            }
            PhoneRoute::Unread => Step::Forward("/api/settings/unread".into(), body, ReplyForm::AsItIs),
            PhoneRoute::Action { thread, action } => {
                let value = json_of(body.as_deref().unwrap_or_default());
                self.check_action(action, value.as_ref(), caller)?;
                let body = if *action == "open" { open_body(value.as_ref()) } else { body };
                Step::Forward(format!("/api/threads/{thread}/{action}"), body, ReplyForm::AsItIs)
            }
            // Their requests end before this step.
            PhoneRoute::Pair | PhoneRoute::Files => return Err(CLOSED),
        })
    }

    fn check_action(&self, action: &str, value: Option<&Lossless>, caller: &Caller) -> Result<(), Refusal> {
        const CLOSED: Refusal = (404, NO_ROUTE);
        let durations: &[i64] = match action {
            "drawer-in" => &DRAWER_DURATIONS_MS,
            "mute" => &MUTE_DURATIONS_MS,
            "unmute" => &[],
            "answer" => {
                // A decision needs the approve switch, an answer the answer switch.
                let is_approval = value.is_some_and(|value| value.get("decision").is_some());
                if !(if is_approval { self.approve_ready() } else { self.answer_ready() }) {
                    return Err(CLOSED);
                }
                if !value.is_some_and(is_valid_answer) {
                    return Err((400, "Invalid answer."));
                }
                let right = if is_approval { Right::Approve } else { Right::Answer };
                return self.device_denial(&caller.id, right).map_or(Ok(()), |denied| Err((403, denied)));
            }
            // The engine checks the body.
            "message" if !self.message_ready() => return Err(CLOSED),
            "message" => {
                let denied = self.device_denial(&caller.id, Right::Message);
                return denied.map_or(Ok(()), |denied| Err((403, denied)));
            }
            _ => return Ok(()),
        };
        let is_duration = |value: &Lossless| matches!(value.get("durationMs"), Some(Lossless::Number(ms)) if durations.iter().any(|own| *own as f64 == *ms));
        let is_valid = value
            .is_some_and(|value| has_fields(value, &[]) || (has_fields(value, &["durationMs"]) && is_duration(value)));
        if is_valid { Ok(()) } else { Err((400, "Invalid ASB session action.")) }
    }

    /// Each phone can read 20 older chat pages in a minute.
    fn count_older_read(&self, id: &str) -> bool {
        let now = self.now();
        let is_recent = |at: &i64| *at > now - OLDER_READS_WINDOW_MS;
        let reads = &mut self.state_mut().older_chat_reads;
        // The clock can go back, so the older reads of another phone stay as long as its last one is recent.
        reads.retain(|_, times| times.last().is_some_and(is_recent));
        let own = reads.entry(id.to_owned()).or_default();
        if own.iter().filter(|at| is_recent(at)).count() >= OLDER_READS {
            return false;
        }
        own.retain(is_recent);
        own.push(now);
        true
    }
}

type Refusal = (u16, &'static str);
type Checked = Result<Step, Refusal>;

enum Step {
    Hello,
    /// The path, the body, and the form of the reply.
    Forward(String, Option<Vec<u8>>, ReplyForm),
}

/// The upload of a device that runs.
pub(super) struct UploadMark {
    gateway: Gateway,
    id: String,
}

impl Drop for UploadMark {
    fn drop(&mut self) {
        let mut state = self.gateway.state_mut();
        if let Some(count) = state.uploading.get_mut(&self.id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.uploading.remove(&self.id);
            }
        }
    }
}

/// An open from the phone sends no activation token, and passes `via` (`resume`, `cli`, or `rune`) when given.
fn open_body(value: Option<&Lossless>) -> Option<Vec<u8>> {
    let via = value.filter(|value| has_fields(value, &["via"])).and_then(|value| text_of(value.get("via")));
    match via.map(Units::to_string_lossy).as_deref() {
        Some("resume") => Some(br#"{"via":"resume"}"#.to_vec()),
        Some("cli") => Some(br#"{"via":"cli"}"#.to_vec()),
        Some("rune") => Some(br#"{"via":"rune"}"#.to_vec()),
        _ => None,
    }
}
