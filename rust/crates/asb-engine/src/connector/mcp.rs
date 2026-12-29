//! The MCP endpoint (`createConnector` in `scripts/asb-connector.mjs`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;

use asb_core::connector::{UsageUpdate, client_name, record_use};
use asb_core::connector_accounts::{ConnectorAccount, account_of};
use asb_core::js::{self, Lossless, Units};
use sha2::{Digest, Sha256};

use crate::http::{Reply, Request, RequestUrl, Response, Server, ServerSettings};

use super::events::{Events, EventsError, EventsOptions, Work};
use super::gateway_client::{DeviceCheck, GatewayFn};
use super::tools::{self, ToolEnv};
use super::{connectors_of, constant_time, gateway_of, node_base64, secret_text};

const LEGACY: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
const MODERN: &[&str] = &["2026-07-28"];
const META: &str = "io.modelcontextprotocol/protocolVersion";
const ORIGINS: &[&str] = &["https://claude.ai", "https://claude.com"];
const CHECK: &str = "x-asb-connector-check";
const BODY_LIMIT: usize = 256 * 1024;

pub type CurrentFn = Rc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<Lossless>>>>>;

type Later = Rc<dyn Fn(f64, Box<dyn FnOnce()>) -> u64>;

/// `setTimeout` and `clearTimeout`.
#[derive(Clone)]
pub struct Timers {
    pub later: Later,
    pub clear: Rc<dyn Fn(u64)>,
}

pub struct UsageOptions {
    pub file: PathBuf,
    pub on_error: Rc<dyn Fn()>,
}

pub struct ConnectorOptions {
    pub version: String,
    pub inbox_dir: PathBuf,
    pub now: Rc<dyn Fn() -> f64>,
    pub timers: Timers,
    pub request: GatewayFn,
    /// The config of the moment. Each request uses the device token of the label of its path.
    pub current: CurrentFn,
    /// `None` keeps no subscriptions.
    pub events: Option<EventsOptions>,
    /// `None` counts no requests.
    pub usage: Option<UsageOptions>,
}

pub struct Connector {
    pub events: Option<Rc<Events>>,
    usage: Option<Rc<Usage>>,
    work: Work,
}

impl Connector {
    /// What the baseline does at the `close` event of the server: the last counts go to the file, and the events stop. Open tool calls and open
    /// POSTs to a callback still run to their end.
    pub async fn close(&self) {
        if let Some(events) = &self.events {
            events.stop();
        }
        if let Some(usage) = &self.usage {
            usage.save().await;
        }
        self.work.finished().await;
        if let Some(events) = &self.events {
            events.finished().await;
        }
    }
}

struct State {
    version: String,
    inbox_dir: PathBuf,
    now: Rc<dyn Fn() -> f64>,
    current: CurrentFn,
    device: Rc<DeviceCheck>,
    /// The times of the last hour, by `sender>target`.
    account_sends: Rc<RefCell<HashMap<String, Vec<f64>>>>,
    /// The times of the last hour, by label.
    resume_times: Rc<RefCell<HashMap<String, Vec<f64>>>>,
    callers: RefCell<HashMap<String, Caller>>,
    /// Moves a caller to the end. It is not the clock: two calls in one millisecond, or a clock step backward, keep insertion order.
    caller_order: Cell<u64>,
    usage: Option<Rc<Usage>>,
    events: Option<Rc<Events>>,
    work: Work,
}

struct Caller {
    paths: HashMap<String, f64>,
    until: f64,
    order: u64,
}

/// Listens on `127.0.0.1`. A fault in one request is a 500 with an empty body; the server goes on.
pub async fn serve(options: ConnectorOptions, port: u16) -> std::io::Result<(Server, Connector)> {
    js::keep_time_zone();
    let ConnectorOptions { version, inbox_dir, now, timers, request, current, events, usage } = options;
    let device = Rc::new(DeviceCheck { request, now: now.clone(), verified: RefCell::default() });
    let usage = usage.map(|options| {
        Rc::new(Usage {
            options,
            timers: timers.clone(),
            now: now.clone(),
            current: current.clone(),
            pending: RefCell::default(),
            timer: Cell::new(None),
            saving: tokio::sync::Mutex::new(()),
        })
    });
    let events = events.map(|options| {
        Rc::new(Events::new(options, inbox_dir.clone(), current.clone(), device.clone(), now.clone(), timers))
    });
    let work = Work::default();
    let connector = Connector { events: events.clone(), usage: usage.clone(), work: work.clone() };
    let state = Rc::new(State {
        version,
        inbox_dir,
        now,
        current,
        device,
        account_sends: Rc::default(),
        resume_times: Rc::default(),
        callers: RefCell::default(),
        caller_order: Cell::new(0),
        usage,
        events,
        work,
    });
    let server = Server::listen(
        SocketAddr::from(([127, 0, 0, 1], port)),
        ServerSettings::CONNECTOR,
        None,
        move |request, response| {
            let state = state.clone();
            async move {
                if let Err(response) = handle(state, request, response).await {
                    let _ = response.send(Reply::new(500));
                }
            }
        },
    )
    .await?;
    Ok((server, connector))
}

async fn handle(state: Rc<State>, request: Request, response: Response) -> Result<(), Response> {
    if blocked(&state, &request) {
        response.send(Reply::new(429).header("retry-after", "60").header("cache-control", "no-store"));
        return Ok(());
    }
    let path = RequestUrl::parse(&request.target, "http://asb").map(|url| url.path).unwrap_or_default();
    let config = (state.current)().await;
    let Some((label, entry)) = entry_of(config.as_ref(), path.as_bytes()) else {
        note_wrong(&state, &request, path.as_bytes());
        // Every other path looks like no server at all.
        response.send(Reply::new(404).header("cache-control", "no-store"));
        return Ok(());
    };
    let usage = state.usage.as_ref().filter(|_| request.header(CHECK).is_none_or(|value| value.is_empty()));
    if let Some(usage) = usage {
        usage.count(&label);
    }
    // An empty Origin is absent: `headers.origin` is falsy, so it is not refused.
    if let Some(origin) = request.header("origin").filter(|origin| !origin.is_empty())
        && !ORIGINS.contains(&origin.as_str())
    {
        send_error(response, 403, Lossless::Null, -32600, "This origin may not use the ASB connector.", None);
        return Ok(());
    }
    if request.method != "POST" {
        response.send(Reply::new(405).header("allow", "POST").header("cache-control", "no-store"));
        return Ok(());
    }
    let protocol = request.header("mcp-protocol-version");
    let mcp_method = request.header("mcp-method");
    let mcp_name = request.header("mcp-name").unwrap_or_default();
    let mut body = request.body;
    let mut bytes = Vec::new();
    while let Some(chunk) = body.chunk().await {
        let Ok(chunk) = chunk else {
            send_error(response, 400, Lossless::Null, -32700, "Parse error", None);
            return Ok(());
        };
        if bytes.len() + chunk.len() > BODY_LIMIT {
            send_error(response, 413, Lossless::Null, -32600, "The request is too large.", None);
            return Ok(());
        }
        bytes.extend_from_slice(&chunk);
    }
    drop(body);
    let _work = state.work.begin();
    let Ok(message) = js::parse_lossless(&String::from_utf8_lossy(&bytes)) else {
        send_error(response, 400, Lossless::Null, -32700, "Parse error", None);
        return Ok(());
    };
    let method = text_field(&message, "method").filter(|_| text_field(&message, "jsonrpc").as_deref() == Some("2.0"));
    let Some(method) = method else {
        send_error(response, 400, Lossless::Null, -32600, "Send one JSON-RPC request per POST.", None);
        return Ok(());
    };
    // A notification (for example notifications/initialized) needs no work here.
    let Some(id) = message.get("id").cloned() else {
        response.send(Reply::new(202).header("cache-control", "no-store"));
        return Ok(());
    };
    let params = match message.get("params") {
        Some(value @ (Lossless::Object(_) | Lossless::Array(_))) => value.clone(),
        _ => object(&[]),
    };
    let requested = params.get("_meta").and_then(|meta| text_field(meta, META));
    let modern = requested.is_some() || protocol.as_deref().is_some_and(|version| MODERN.contains(&version));
    let mismatch = |response, what: &str| {
        send_error(response, 400, id.clone(), -32020, format!("Header mismatch: {what}.").as_str(), None);
        Ok(())
    };
    if modern {
        // 2026-07-28: each request names its version in `_meta`, and the headers mirror the body.
        let Some(requested) = requested.filter(|requested| protocol.as_ref() == Some(requested)) else {
            return mismatch(response, "MCP-Protocol-Version does not match the request metadata");
        };
        if !MODERN.contains(&requested.as_str()) {
            let supported: Vec<&str> = MODERN.iter().chain(LEGACY).copied().collect();
            let data = object(&[("supported", string_list(&supported)), ("requested", text(&requested))]);
            send_error(response, 400, id, -32022, "Unsupported protocol version", Some(data));
            return Ok(());
        }
        if mcp_method.as_ref() != Some(&method) {
            return mismatch(response, "Mcp-Method does not match the request method");
        }
        if method == "tools/call" && params.get("name") != Some(&text(&decode_name(&mcp_name))) {
            return mismatch(response, "Mcp-Name does not match the tool name");
        }
    }
    let account = account_of(&label, text_field(&entry, "app").as_deref(), text_field(&entry, "title").as_deref());
    if method == "initialize"
        && !modern
        && let Some(usage) = usage
    {
        let client = params.get("clientInfo").and_then(|info| match info.get("name") {
            Some(Lossless::String(name)) => client_name(name),
            _ => None,
        });
        usage.hello(&label, client).await;
    }
    let call = MethodCall { label, entry, account, params, modern };
    match call_method(&state, &method, &call).await {
        Ok(value) => send_result(response, &id, modern, value),
        Err(Refusal::Fault) => return Err(response),
        Err(Refusal::Rpc { status, code, message, data }) => {
            send_error(response, if modern { status } else { 200 }, id, code, message, data);
        }
    }
    Ok(())
}

struct MethodCall {
    label: String,
    entry: Lossless,
    account: ConnectorAccount,
    params: Lossless,
    modern: bool,
}

enum Refusal {
    /// `status` is for the modern version; a legacy client gets 200.
    Rpc { status: u16, code: i64, message: Units, data: Option<Lossless> },
    /// A fault of the request: HTTP 500 with an empty body.
    Fault,
}

fn refusal(status: u16, code: i64, message: &str) -> Refusal {
    Refusal::Rpc { status, code, message: message.into(), data: None }
}

async fn call_method(state: &State, method: &str, call: &MethodCall) -> Result<Lossless, Refusal> {
    let MethodCall { label, entry, account, params, modern } = call;
    let instructions = text(&format!(
        "{} This connector is {} (app {}, label {label}).",
        tools::INSTRUCTIONS,
        account.title,
        account.app_name
    ));
    let capabilities = object(&[("tools", object(&[])), ("events", object(&[]))]);
    let server_info = object(&[
        ("name", text("asb-connector")),
        ("title", text("Agent Switch Board")),
        ("version", text(&state.version)),
    ]);
    let cached = [("ttlMs", Lossless::Number(3_600_000.0)), ("cacheScope", text("public"))];
    let cache = if *modern { &cached[..] } else { &[] };
    Ok(match method {
        "initialize" if !modern => {
            let version = text_field(params, "protocolVersion").filter(|version| LEGACY.contains(&version.as_str()));
            object(&[
                ("protocolVersion", text(version.as_deref().unwrap_or(LEGACY[0]))),
                ("capabilities", capabilities),
                ("serverInfo", server_info),
                ("instructions", instructions),
            ])
        }
        "server/discover" if *modern => {
            let own = [
                ("supportedVersions", string_list(MODERN)),
                ("capabilities", capabilities),
                ("instructions", instructions),
                ("_meta", object(&[("io.modelcontextprotocol/serverInfo", server_info)])),
            ];
            object(&[&own, cache].concat())
        }
        "ping" => object(&[]),
        "events/list" => object(&[&[("events", Lossless::Array(vec![tools::inbox_event()]))], cache].concat()),
        "events/subscribe" | "events/unsubscribe" => {
            let Some(events) = &state.events else {
                return Err(refusal(500, -32603, "This connector does not deliver events."));
            };
            let result = if method == "events/subscribe" {
                events.subscribe(label, entry, params).await
            } else {
                events.unsubscribe(label, params)
            };
            result.map_err(|error| match error {
                EventsError::Rpc { code, message, data } => {
                    Refusal::Rpc { status: 400, code, message: message.into(), data }
                }
                EventsError::Fault(_) => Refusal::Fault,
            })?
        }
        "tools/list" => object(&[&[("tools", tools::tools().clone())], cache].concat()),
        "tools/call" => {
            let name = params.get("name").and_then(|name| match name {
                Lossless::String(name) => Some(name.to_string_lossy()),
                _ => None,
            });
            let is_tool = |name: &str| {
                matches!(name, "board" | "send_message" | "open_session" | "message_account" | "inbox" | "ack_inbox")
            };
            match name.as_deref() {
                // Clients cache the tool list for 1 hour and may retry a protocol error.
                Some("duet_sync") => tools::result_of("Unknown tool: duet_sync. ASB no longer has this tool.", true),
                Some(name) if is_tool(name) => {
                    let input = match params.get("arguments") {
                        Some(value @ (Lossless::Object(_) | Lossless::Array(_))) => value.clone(),
                        _ => object(&[]),
                    };
                    tools::call_tool(name, &input, &tool_env(state, call)).await
                }
                _ => {
                    let name = tools::js_string(params.get("name")).map_err(|_| Refusal::Fault)?;
                    let message = name.between("Unknown tool: ", "");
                    return Err(Refusal::Rpc { status: 400, code: -32602, message, data: None });
                }
            }
        }
        _ => return Err(refusal(404, -32601, "Method not found")),
    })
}

fn tool_env(state: &State, call: &MethodCall) -> ToolEnv {
    ToolEnv {
        label: call.label.clone(),
        account: call.account.clone(),
        gateway: gateway_of(&call.entry),
        device: state.device.clone(),
        inbox_dir: state.inbox_dir.clone(),
        now: state.now.clone(),
        account_sends: state.account_sends.clone(),
        resume_times: state.resume_times.clone(),
        events: state.events.clone(),
        current: state.current.clone(),
    }
}

fn send_json(response: Response, reply: Reply, value: &Lossless) {
    let reply = reply.header("cache-control", "no-store").header("content-type", "application/json");
    response.send(reply.chunked(js::stringify_lossless(value).into_bytes()));
}

fn send_result(response: Response, id: &Lossless, modern: bool, value: Lossless) {
    let kind = [("resultType", text("complete"))];
    let mut result = object(if modern { &kind } else { &[] });
    if let (Lossless::Object(result), Lossless::Object(fields)) = (&mut result, value) {
        result.extend(fields);
    }
    send_json(response, Reply::new(200), &object(&[("jsonrpc", text("2.0")), ("id", id.clone()), ("result", result)]));
}

fn send_error(
    response: Response,
    status: u16,
    id: Lossless,
    code: i64,
    message: impl Into<Units>,
    data: Option<Lossless>,
) {
    let mut error = vec![("code", Lossless::Number(code as f64)), ("message", Lossless::String(message.into()))];
    error.extend(data.map(|data| ("data", data)));
    let reply = Reply::new(status);
    let reply = if status == 413 { reply.header("connection", "close") } else { reply };
    send_json(response, reply, &object(&[("jsonrpc", text("2.0")), ("id", id), ("error", object(&error))]));
}

fn text(value: &str) -> Lossless {
    Lossless::String(Units::from(value))
}

fn object(entries: &[(&str, Lossless)]) -> Lossless {
    Lossless::Object(entries.iter().map(|(key, value)| (Units::from(*key), value.clone())).collect())
}

fn string_list(items: &[&str]) -> Lossless {
    Lossless::Array(items.iter().copied().map(text).collect())
}

fn text_field(value: &Lossless, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Lossless::String(units)) => Some(units.to_string_lossy()),
        _ => None,
    }
}

/// The pairing whose path is this path, by a timing-safe compare with every secret.
fn entry_of(config: Option<&Lossless>, path: &[u8]) -> Option<(String, Lossless)> {
    let Lossless::Object(connectors) = connectors_of(config) else { return None };
    let mut found = None;
    for (label, entry) in connectors {
        let endpoint = format!("/mcp/{}", secret_text(&entry, "secret"));
        if constant_time(path, endpoint.as_bytes()) && found.is_none() {
            found = Some((label.to_string_lossy(), entry));
        }
    }
    found
}

fn blocked(state: &State, request: &Request) -> bool {
    let Some(caller) = caller_of(request) else { return false };
    state.callers.borrow().get(&caller).is_some_and(|record| record.until > (state.now)())
}

fn note_wrong(state: &State, request: &Request, path: &[u8]) {
    let Some(caller) = caller_of(request).filter(|_| path.starts_with(b"/mcp/")) else { return };
    let now = (state.now)();
    let mut callers = state.callers.borrow_mut();
    let mut record = callers.remove(&caller).unwrap_or(Caller { paths: HashMap::new(), until: 0.0, order: 0 });
    if callers.len() >= 256 {
        let oldest = callers.iter().min_by_key(|(_, record)| record.order).map(|(key, _)| key.clone());
        if let Some(oldest) = oldest {
            callers.remove(&oldest);
        }
    }
    record.paths.retain(|_, at| *at > now - 60_000.0);
    record.paths.insert(hex(&Sha256::digest(path)), now);
    let order = state.caller_order.get().wrapping_add(1);
    state.caller_order.set(order);
    record.order = order;
    if record.paths.len() >= 20 {
        record.paths.clear();
        record.until = now + 60_000.0;
    }
    callers.insert(caller, record);
}

fn caller_of(request: &Request) -> Option<String> {
    let header = request.header("x-forwarded-for")?;
    // JavaScript `trim` keeps U+0085, so it is a different caller from the address without it.
    let last = js::trim(header.rsplit(',').next().unwrap_or(""));
    let units = Units::from(last).slice(0, Some(64));
    let caller = units.to_string_lossy();
    (!caller.is_empty()).then_some(caller)
}

fn decode_name(value: &str) -> String {
    let encoded = value.strip_prefix("=?base64?").and_then(|rest| rest.strip_suffix("?="));
    encoded.map_or_else(|| value.to_owned(), |text| String::from_utf8_lossy(&node_base64(text)).into_owned())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Counts the requests of each label and saves them at most once in 5 s, and at once after a hello. A save adds the counts to what the file
/// holds, so this service and the CLI never overwrite each other. It skips a label that is not paired any more, so a late save cannot bring back a
/// label that unpair removed.
struct Usage {
    options: UsageOptions,
    timers: Timers,
    now: Rc<dyn Fn() -> f64>,
    current: CurrentFn,
    /// In the order of their first request, which is the order of new labels in the file.
    pending: RefCell<Vec<(String, UsageUpdate)>>,
    timer: Cell<Option<u64>>,
    /// One save at a time, in the order of the calls.
    saving: tokio::sync::Mutex<()>,
}

impl Usage {
    fn change(&self, label: &str, edit: impl FnOnce(&mut UsageUpdate)) {
        let mut pending = self.pending.borrow_mut();
        let index = pending.iter().position(|(known, _)| known == label).unwrap_or_else(|| {
            pending.push((label.to_owned(), UsageUpdate { count: 0.0, at_ms: None, client: None }));
            pending.len() - 1
        });
        edit(&mut pending[index].1);
    }

    fn count(self: &Rc<Self>, label: &str) {
        let now = (self.now)();
        self.change(label, |update| {
            update.count += 1.0;
            update.at_ms = Some(now);
        });
        if self.timer.get().is_none() {
            let usage = self.clone();
            let save = move || {
                tokio::task::spawn_local(async move { usage.save().await });
            };
            self.timer.set(Some((self.timers.later)(5_000.0, Box::new(save))));
        }
    }

    async fn hello(&self, label: &str, client: Option<Units>) {
        if client.is_some() {
            self.change(label, |update| update.client = client);
        }
        self.save().await;
    }

    async fn save(&self) {
        if let Some(id) = self.timer.take() {
            (self.timers.clear)(id);
        }
        let batch = self.pending.take();
        let _turn = self.saving.lock().await;
        if batch.is_empty() {
            return;
        }
        let paired: Vec<String> = match connectors_of((self.current)().await.as_ref()) {
            Lossless::Object(connectors) => connectors.keys().map(|label| label.to_string_lossy()).collect(),
            _ => Vec::new(),
        };
        let updates: Vec<_> = batch.into_iter().filter(|(label, _)| paired.contains(label)).collect();
        if record_use(&self.options.file, &updates).is_err() {
            (self.options.on_error)();
        }
    }
}
