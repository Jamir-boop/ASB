//! Lightweight newline-delimited JSON-RPC MCP server over stdio matching
//! `@modelcontextprotocol/sdk` 1.30.0. Shared by the Codex, agy, and mcode servers.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{self, Read as _};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::LazyLock;
use std::task::{Context, Poll};
use std::time::Duration;

use asb_core::js;
use asb_core::program::write_stdout;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::spawn_local;

use crate::host::LocalFuture;
use crate::peer::MAX_LINE_LENGTH;
use crate::tools::{LIST_SESSIONS_INPUT, SEND_MESSAGE_INPUT};
use crate::version::VERSION;
use crate::zod::{self, Field, Schema, TextRule, list_of};

/// Maximum input buffer size before the stdio transport closes (10 MiB, matching SDK 1.30.0).
pub const MAX_BUFFER_BYTES: usize = 10 * 1024 * 1024;

/// Default timeout for server-to-client `elicitation/create` requests (60 s, matching SDK 1.30.0).
pub const DEFAULT_ELICIT_TIMEOUT_MS: u64 = 60_000;

/// Read chunk size (64 KiB) for linear-time line scanning.
const READ_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum safe IEEE 754 integer (`Number.MAX_SAFE_INTEGER`).
const MAX_SAFE_INT: f64 = 9_007_199_254_740_991.0;

/// Protocol versions recognized by MCP SDK 1.30.0.
const KNOWN_PROTOCOL_VERSIONS: [&str; 5] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"];

const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

const CODEX_POLICY_ENUM_NAMES: [&str; 4] =
    ["Default: accept every message", "Accept: receive", "Hold: keep back", "Refuse: reject"];

/// Why `McpServer::run` returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// Stdin reached normal EOF. For Codex, `on_close` is NOT invoked here.
    Eof,
    /// Input buffer exceeded `MAX_BUFFER_BYTES`; `on_close` was invoked once.
    BufferOverflow,
    /// Explicit server close was requested; `on_close` was invoked once.
    Closed,
}

/// Result returned by a registered tool handler.
#[derive(Clone, Debug)]
pub enum ToolResult {
    /// `{"content":[{"type":"text","text":"<compact JSON>"}]}`
    Json(Value),
    /// `{"content":[]}`
    Empty,
}

impl ToolResult {
    fn into_json(self) -> Value {
        match self {
            Self::Json(value) => json!({ "content": [{ "type": "text", "text": js::stringify(&value) }] }),
            Self::Empty => json!({ "content": [] }),
        }
    }
}

/// Answer returned by `McpContext::elicit_form`.
#[derive(Clone, Debug, PartialEq)]
pub struct ElicitAnswer {
    pub action: String,
    pub content: Option<Value>,
}

/// Tool call handler function type.
pub type ToolHandler = Rc<dyn Fn(Value, Option<Value>, McpContext) -> LocalFuture<'static, io::Result<ToolResult>>>;

/// One registered MCP tool with its advertised JSON Schema and its check.
#[derive(Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema_json: Value,
    pub validator: &'static Schema,
    pub annotations: Option<Value>,
    pub meta: Option<Value>,
    pub handler: ToolHandler,
}

impl ToolSpec {
    fn to_listed(&self) -> Value {
        let mut tool =
            json!({ "name": self.name, "description": self.description, "inputSchema": self.input_schema_json });
        if let Some(annotations) = &self.annotations {
            tool["annotations"] = annotations.clone();
        }
        tool["execution"] = json!({ "taskSupport": "forbidden" });
        if let Some(meta) = &self.meta {
            tool["_meta"] = meta.clone();
        }
        tool
    }
}

/// Server configuration passed to `McpServer::new`.
pub struct ServerConfig {
    pub name: &'static str,
    pub version: String,
    pub instructions: &'static str,
    pub elicit_timeout: Duration,
    pub max_buffer_bytes: usize,
    pub on_close: Option<Rc<dyn Fn()>>,
    /// When `true` (default), `run` waits for all in-flight tool tasks after the read loop ends.
    /// When `false` (mcode, which exits via `process.exit(0)` after `cleanup` and `close()`),
    /// `run` stops waiting for remaining tool calls as soon as `close()` is called.
    pub wait_calls_on_close: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            name: "asb-bridge",
            version: VERSION.clone(),
            instructions: "Message other agents.",
            elicit_timeout: Duration::from_millis(DEFAULT_ELICIT_TIMEOUT_MS),
            max_buffer_bytes: MAX_BUFFER_BYTES,
            on_close: None,
            wait_calls_on_close: true,
        }
    }
}

/// Extracts and validates the Codex caller thread UUID from `_meta`.
///
/// Order:
/// 1. `x-codex-turn-metadata` (object or JSON string) with valid UUID `thread_id`.
/// 2. `_meta.threadId` if present and non-null (a non-UUID fails immediately without fallback).
/// 3. `_meta.thread_id`.
pub fn caller_thread(meta: Option<&Value>) -> io::Result<String> {
    static TURN: LazyLock<Schema> = LazyLock::new(|| Schema::Object(vec![("thread_id", Field::Needed(zod::uuid()))]));
    let turn = match meta.and_then(|meta| meta.get("x-codex-turn-metadata")) {
        Some(Value::String(text)) => js::parse(text).ok(),
        turn => turn.cloned(),
    };
    if let Some(turn) = turn.and_then(|turn| TURN.fit(&turn)) {
        return Ok(turn["thread_id"].as_str().unwrap_or_default().to_owned());
    }
    let id = meta.and_then(|meta| match meta.get("threadId") {
        None | Some(Value::Null) => meta["thread_id"].as_str(),
        Some(_) => meta["threadId"].as_str(),
    });
    let id = id.unwrap_or_default();
    zod::check_uuid("threadId in the _meta of the call", id)?;
    Ok(id.to_owned())
}

/// Validates tool arguments against `schema`.
pub fn validate_tool_args(tool_name: &str, schema: &Schema, arguments: Option<&Value>) -> Result<Value, String> {
    schema.parse(arguments).map_err(|error| {
        format!("MCP error -32602: Input validation error: Invalid arguments for tool {tool_name}: {error}")
    })
}

/// The parameters of `session_start`.
pub fn session_start_validator() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> =
        LazyLock::new(|| Schema::Object(vec![("cwd", Field::Needed(Schema::Text(vec![TextRule::AbsolutePath])))]));
    &SCHEMA
}

/// The parameters of `list_sessions`.
pub fn list_sessions_validator() -> &'static Schema {
    &LIST_SESSIONS_INPUT
}

/// Shared validator for `send_message` (matches `SEND_MESSAGE_INPUT`).
pub fn send_message_validator() -> &'static Schema {
    &SEND_MESSAGE_INPUT
}

/// Shared validator for `status`: `{}`.
pub fn empty_object_validator() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| Schema::Object(vec![]));
    &SCHEMA
}

/// The parameters of `inbox`.
pub fn inbox_validator() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> =
        LazyLock::new(|| Schema::Object(vec![("view", Field::Needed(zod::one_of(&["policy", "held"])))]));
    &SCHEMA
}

/// Advertised JSON Schema for `session_start`.
pub fn session_start_schema_json() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": { "cwd": { "type": "string" } },
        "required": ["cwd"]
    })
}

/// Advertised JSON Schema for `list_sessions`.
pub fn list_sessions_schema_json() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": { "nameContains": { "type": "string", "minLength": 1, "maxLength": 128 } }
    })
}

/// Advertised JSON Schema for `send_message`.
pub fn send_message_schema_json() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "sessionId": { "type": "string" },
            "reference": { "type": "string" },
            "text": { "type": "string", "minLength": 1, "maxLength": MAX_LINE_LENGTH },
            "notify_when_idle": { "default": false, "type": "boolean" }
        }
    })
}

/// Advertised JSON Schema for `status`.
pub fn status_schema_json() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {}
    })
}

/// Advertised JSON Schema for `inbox`.
pub fn inbox_schema_json() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "view": { "type": "string", "enum": ["policy", "held"] }
        },
        "required": ["view"]
    })
}

/// Policy elicitation schema with optional `enumNames`.
pub fn inbox_policy_schema(enum_names: Option<&[&str]>) -> Value {
    let mut policy = json!({
        "type": "string",
        "title": "Inbox",
        "enum": ["default", "accept", "hold", "refuse"]
    });
    if let Some(names) = enum_names {
        policy["enumNames"] = json!(names);
    }
    json!({
        "type": "object",
        "properties": { "policy": policy },
        "required": ["policy"]
    })
}

/// Policy elicitation schema used by Codex (includes `enumNames`).
pub fn codex_inbox_policy_schema() -> Value {
    inbox_policy_schema(Some(&CODEX_POLICY_ENUM_NAMES))
}

/// Policy elicitation schema used by agy and mcode (without `enumNames`).
pub fn simple_inbox_policy_schema() -> Value {
    inbox_policy_schema(None)
}

/// Exact tool metadata constants for Codex, agy, and mcode.
pub mod descriptions {
    pub const CODEX_SESSION_START: &str = "Bind the native SessionStart lifecycle hook and start the receiver.";
    pub const CODEX_LIST_SESSIONS: &str = "List agents here and on other machines of the group (remote: true). Send by reference if an entry has one, else by sessionId. Names, folders, and IDs can repeat: a sessionId goes to the local agent first. Status is idle or busy now only. agent is claude or codex. nameContains: part of name.";
    pub const CODEX_SEND_MESSAGE: &str = "Send text to one agent. Its answer enters the current Codex turn, or starts one if the task is idle. Batch what you say into one message: a rapid burst to one agent is refused. Give sessionId (UUID from list_sessions) or reference (asb:<m>/<h> or asb:1/... as given: exactly that session, on any machine of the group). notify_when_idle alone sends nothing and asks for one idle notice (only for a session on this machine).";
    pub const CODEX_STATUS: &str = "Show receiver and recent outcomes. It starts at the first turn; no tool restarts it. A null replyAddress in a turn means untrusted hooks or a failed SessionStart: ask the user to check hook trust. Check unknown outcomes before resending.";
    pub const CODEX_INBOX: &str = "Ask the user in a dialog. view: policy (accept, hold, refuse, default), held (how many wait). Only the answer releases held input. Held text stays out of your context.";

    pub const AGY_LIST_SESSIONS: &str = "List ASB peers here and on other machines. Send by reference or by sessionId.";
    pub const AGY_SEND_MESSAGE: &str =
        "Send plain text to one ASB peer by reference or sessionId. notify_when_idle alone asks for an idle notice.";
    pub const AGY_STATUS: &str = "Show the ASB receiver and recent outcomes. Check unknown outcomes before resending.";
    pub const AGY_INBOX: &str =
        "Check the held count or ask the user to change the inbox policy. Held text stays out of context.";
}

/// Annotations helpers preserving exact SDK key order.
pub fn annotations_readonly() -> Value {
    json!({ "readOnlyHint": true, "openWorldHint": false })
}

pub fn annotations_open_world(open: bool) -> Value {
    json!({ "openWorldHint": open })
}

pub fn hidden_ui_meta() -> Value {
    json!({ "ui": { "visibility": [] } })
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RequestIdKey {
    Number(i64),
    Text(String),
}

type PendingReply = oneshot::Sender<Result<Value, (i64, String)>>;
type InFlightCall = (u64, Rc<Cell<bool>>);

struct ServerState {
    config: ServerConfig,
    tools: Vec<ToolSpec>,
    client_capabilities: RefCell<Option<Value>>,
    next_request_id: Cell<i64>,
    pending_requests: RefCell<HashMap<i64, PendingReply>>,
    next_call_seq: Cell<u64>,
    in_flight_calls: RefCell<HashMap<RequestIdKey, InFlightCall>>,
    out_tx: RefCell<Option<mpsc::UnboundedSender<String>>>,
    closed: Cell<bool>,
    on_close_called: Cell<bool>,
    close_notify: Notify,
}

impl ServerState {
    fn invoke_on_close_once(&self) {
        if !self.on_close_called.replace(true)
            && let Some(cb) = &self.config.on_close
        {
            cb();
        }
    }

    fn shutdown(&self) {
        self.closed.set(true);
        self.pending_requests.borrow_mut().clear();
        let _ = self.out_tx.borrow_mut().take();
        self.invoke_on_close_once();
        self.close_notify.notify_waiters();
    }
}

/// Handle passed to tool handlers for capability checks and server-to-client elicitation.
#[derive(Clone)]
pub struct McpContext(Rc<ServerState>);

impl McpContext {
    /// Returns the `capabilities` object sent by the client in `initialize`, if any.
    pub fn client_capabilities(&self) -> Option<Value> {
        self.0.client_capabilities.borrow().clone()
    }

    /// True if the client advertised `elicitation` capability (any non-null object).
    pub fn has_elicitation_capability(&self) -> bool {
        self.0.client_capabilities.borrow().as_ref().is_some_and(|caps| caps["elicitation"].is_object())
    }

    /// True if the client supports form elicitation (SDK 1.30.0 rule: `elicitation.form` is an object
    /// or `elicitation` is an empty object `{}`).
    pub fn supports_form_elicitation(&self) -> bool {
        let caps = self.0.client_capabilities.borrow();
        let Some(Value::Object(elicit)) = caps.as_ref().map(|caps| &caps["elicitation"]) else {
            return false;
        };
        elicit.get("form").is_some_and(Value::is_object) || elicit.is_empty()
    }

    /// Sends one `elicitation/create` form request, waits up to `config.elicit_timeout` (default 60 s),
    /// validates the reply with `ElicitResultSchema`, and checks `accept` content against `requested_schema`.
    pub async fn elicit_form(&self, message: &str, requested_schema: Value) -> io::Result<ElicitAnswer> {
        if !self.supports_form_elicitation() {
            return Err(io::Error::other("Client does not support form elicitation."));
        }
        let id = self.0.next_request_id.get();
        self.0.next_request_id.set(id + 1);
        let (tx, rx) = oneshot::channel();
        self.0.pending_requests.borrow_mut().insert(id, tx);

        let request = json!({
            "method": "elicitation/create",
            "params": { "mode": "form", "message": message, "requestedSchema": requested_schema },
            "jsonrpc": "2.0",
            "id": id
        });
        self.send_line(&js::stringify(&request))?;

        let timeout = self.0.config.elicit_timeout;
        let response = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => {
                self.0.pending_requests.borrow_mut().remove(&id);
                return Err(io::Error::other("Connection closed"));
            }
            Err(_) => {
                self.0.pending_requests.borrow_mut().remove(&id);
                let cancel = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/cancelled",
                    "params": { "requestId": id, "reason": "McpError: MCP error -32001: Request timed out" }
                });
                let _ = self.send_line(&js::stringify(&cancel));
                return Err(io::Error::other("MCP error -32001: Request timed out"));
            }
        };

        let result = match response {
            Ok(val) => val,
            Err((code, msg)) => return Err(io::Error::other(format!("MCP error {code}: {msg}"))),
        };
        let (action, content) = parse_elicit_result(&result)?;
        if action == "accept"
            && let Some(content_val) = &content
        {
            validate_elicitation_content(content_val, &requested_schema)?;
        }
        Ok(ElicitAnswer { action, content })
    }

    fn send_line(&self, line: &str) -> io::Result<()> {
        if self.0.closed.get() {
            return Err(io::Error::other("MCP transport closed"));
        }
        let tx = self.0.out_tx.borrow();
        let Some(tx) = tx.as_ref() else {
            return Err(io::Error::other("MCP transport not connected"));
        };
        tx.send(format!("{line}\n")).map_err(|_| io::Error::other("MCP stdout closed"))
    }
}

/// The action and the content of an `elicitation/create` reply.
fn parse_elicit_result(result: &Value) -> io::Result<(String, Option<Value>)> {
    static RESULT: LazyLock<Schema> = LazyLock::new(|| {
        let content = Schema::Nullable(Schema::Record(Schema::Unknown.into()).into());
        Schema::Object(vec![
            ("action", Field::Needed(zod::one_of(&["accept", "decline", "cancel"]))),
            ("content", Field::Optional(content)),
        ])
    });
    let result = RESULT.parse(Some(result))?;
    let content = result.get("content").filter(|content| !content.is_null()).cloned();
    Ok((result["action"].as_str().unwrap_or_default().to_owned(), content))
}

/// Validates elicitation `accept` content against `requestedSchema` using SDK 1.30.0 (Ajv `allErrors`) wording.
fn validate_elicitation_content(content: &Value, schema: &Value) -> io::Result<()> {
    let Value::Object(map) = content else {
        return Err(io::Error::other(
            "MCP error -32602: Elicitation response content does not match requested schema: data must be object",
        ));
    };
    let mut errors = Vec::new();
    for name in list_of(schema, "required").iter().filter_map(Value::as_str) {
        if !map.contains_key(name) {
            errors.push(format!("data must have required property '{name}'"));
        }
    }
    if let Some(Value::Object(props)) = schema.get("properties") {
        for (prop_name, prop_schema) in props {
            let Some(val) = map.get(prop_name) else { continue };
            if let Some(expected_type) = prop_schema["type"].as_str() {
                let type_ok = match expected_type {
                    "string" => val.is_string(),
                    "boolean" => val.is_boolean(),
                    "number" => val.is_number(),
                    "integer" => val.as_f64().is_some_and(|number| number.fract() == 0.0),
                    _ => true,
                };
                if !type_ok {
                    errors.push(format!("data/{prop_name} must be {expected_type}"));
                }
            }
            if let Some(Value::Array(allowed)) = prop_schema.get("enum")
                && !allowed.contains(val)
            {
                errors.push(format!("data/{prop_name} must be equal to one of the allowed values"));
            }
        }
    }
    if !errors.is_empty() {
        return Err(io::Error::other(format!(
            "MCP error -32602: Elicitation response content does not match requested schema: {}",
            errors.join(", ")
        )));
    }
    Ok(())
}

/// Custom stdio MCP server with registered tools and exact JSON-RPC framing.
pub struct McpServer {
    state: Rc<ServerState>,
}

impl McpServer {
    pub fn new(config: ServerConfig, tools: Vec<ToolSpec>) -> Self {
        Self {
            state: Rc::new(ServerState {
                config,
                tools,
                client_capabilities: RefCell::new(None),
                next_request_id: Cell::new(0),
                pending_requests: RefCell::new(HashMap::new()),
                next_call_seq: Cell::new(0),
                in_flight_calls: RefCell::new(HashMap::new()),
                out_tx: RefCell::new(None),
                closed: Cell::new(false),
                on_close_called: Cell::new(false),
                close_notify: Notify::new(),
            }),
        }
    }

    pub fn context(&self) -> McpContext {
        McpContext(Rc::clone(&self.state))
    }

    /// Runs the stdio JSON-RPC loop until stdin EOF, explicit `close()`, or buffer overflow (>10 MiB).
    /// Must be called inside a `tokio::task::LocalSet`.
    pub async fn run<R, W>(&self, mut reader: R, mut writer: W) -> io::Result<CloseReason>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin + 'static,
    {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        self.state.out_tx.replace(Some(out_tx));

        let writer_task = spawn_local(async move {
            while let Some(line) = out_rx.recv().await {
                if writer.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                let _ = writer.flush().await;
            }
        });

        let mut buffer = Vec::<u8>::new();
        let mut scan_from = 0usize;
        let mut chunk = vec![0u8; READ_CHUNK_BYTES];
        let mut active_tasks = Vec::new();

        let reason = loop {
            if self.state.closed.get() {
                break CloseReason::Closed;
            }
            let n = tokio::select! {
                biased;
                () = self.state.close_notify.notified() => break CloseReason::Closed,
                res = reader.read(&mut chunk) => match res {
                    Ok(n) => n,
                    // A stdin read error ends input without failing the server.
                    Err(_) => break CloseReason::Eof,
                },
            };
            if n == 0 {
                break CloseReason::Eof;
            }
            // SDK 1.30.0 checks the total buffer size before appending new bytes, even if chunk contains '\n'.
            if buffer.len() + n > self.state.config.max_buffer_bytes {
                self.state.shutdown();
                break CloseReason::BufferOverflow;
            }
            buffer.extend_from_slice(&chunk[..n]);
            let mut line_start = 0usize;
            while let Some(rel) = buffer[scan_from..].iter().position(|&b| b == b'\n') {
                let nl = scan_from + rel;
                let mut end = nl;
                if end > line_start && buffer[end - 1] == b'\r' {
                    end -= 1;
                }
                let line = String::from_utf8_lossy(&buffer[line_start..end]);
                self.dispatch_line(&line, &mut active_tasks);
                line_start = nl + 1;
                scan_from = line_start;
                if self.state.closed.get() {
                    break;
                }
            }
            if line_start > 0 {
                buffer.drain(..line_start);
            }
            scan_from = buffer.len();
            if self.state.closed.get() {
                break CloseReason::Closed;
            }
            // Prune finished tool tasks so active_tasks does not grow unboundedly.
            active_tasks.retain(|h: &tokio::task::JoinHandle<()>| !h.is_finished());
        };

        // The running calls go to their end. After the end of stdin they still write their replies, and a waiting
        // dialog waits for its timeout. After a close or an overflow there is no reply.
        if self.state.config.wait_calls_on_close {
            for handle in active_tasks {
                let _ = handle.await;
            }
        } else {
            let wait_all = async {
                for handle in &mut active_tasks {
                    let _ = handle.await;
                }
            };
            if !self.state.closed.get() {
                tokio::select! {
                    biased;
                    () = self.state.close_notify.notified() => {}
                    () = wait_all => {}
                }
            }
            for handle in active_tasks {
                handle.abort();
            }
        }
        let _ = self.state.out_tx.borrow_mut().take();
        let _ = writer_task.await;
        Ok(reason)
    }

    /// Triggers `on_close` once, fails waiting dialogs, suppresses further replies, and ends `run` immediately.
    pub fn close(&self) {
        self.state.shutdown();
    }

    fn dispatch_line(&self, line: &str, active_tasks: &mut Vec<tokio::task::JoinHandle<()>>) {
        // Only JSON whitespace (SP, HTAB, CR, LF) is permitted around the document; NBSP and BOM are rejected.
        if line.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')) {
            return;
        }
        let Ok(parsed) = js::parse(line) else {
            return;
        };
        let Some(msg) = parse_jsonrpc_message(parsed) else {
            return;
        };
        match msg {
            RpcMessage::Response { id, result } => {
                if let Some(req_id) = response_id_as_i64(&id)
                    && let Some(tx) = self.state.pending_requests.borrow_mut().remove(&req_id)
                {
                    let _ = tx.send(Ok(result));
                }
            }
            RpcMessage::ErrorResponse { id, code, message } => {
                if let Some(id) = id
                    && let Some(req_id) = response_id_as_i64(&id)
                    && let Some(tx) = self.state.pending_requests.borrow_mut().remove(&req_id)
                {
                    let _ = tx.send(Err((code, message)));
                }
            }
            RpcMessage::Notification { method, params } => {
                if method == "notifications/cancelled"
                    && let Some(params) = &params
                    && matches!(params.get("reason"), None | Some(Value::String(_)))
                    && let Some(req_id) = params.get("requestId")
                    && let Some(key) = cancellable_request_id(req_id)
                    && let Some((_, cancelled)) = self.state.in_flight_calls.borrow().get(&key)
                {
                    cancelled.set(true);
                }
            }
            RpcMessage::Request { id, method, params } => {
                self.dispatch_request(id, &method, params, active_tasks);
            }
        }
    }

    fn dispatch_request(
        &self,
        id: Value,
        method: &str,
        params: Option<Value>,
        active_tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    ) {
        match method {
            "initialize" => {
                let Some((params, requested)) =
                    params.as_ref().and_then(|params| Some((params, params["protocolVersion"].as_str()?)))
                else {
                    self.send_error(id, -32602, "Invalid params: initialize needs a protocolVersion text.");
                    return;
                };
                if let Some(caps) = params.get("capabilities") {
                    self.state.client_capabilities.replace(Some(caps.clone()));
                }
                let negotiated =
                    Some(requested).filter(|v| KNOWN_PROTOCOL_VERSIONS.contains(v)).unwrap_or(LATEST_PROTOCOL_VERSION);
                let config = &self.state.config;
                let result = json!({
                    "protocolVersion": negotiated,
                    "capabilities": { "tools": { "listChanged": true } },
                    "serverInfo": { "name": config.name, "version": config.version },
                    "instructions": config.instructions
                });
                self.send_result(id, result);
            }
            "ping" => {
                self.send_result(id, json!({}));
            }
            "tools/list" => {
                let tools: Vec<Value> = self.state.tools.iter().map(ToolSpec::to_listed).collect();
                self.send_result(id, json!({ "tools": tools }));
            }
            "tools/call" => {
                static CALL: LazyLock<Schema> = LazyLock::new(|| {
                    let arguments = Schema::Record(Schema::Unknown.into());
                    Schema::Object(vec![
                        ("name", Field::Needed(zod::text())),
                        ("arguments", Field::Optional(arguments)),
                        ("task", Field::Optional(Schema::Unknown)),
                        ("_meta", Field::Optional(Schema::Unknown)),
                    ])
                });
                let params = match CALL.parse(params.as_ref()) {
                    Ok(params) => params,
                    Err(error) => {
                        self.send_error(id, -32603, &format!("Invalid params: {error}"));
                        return;
                    }
                };
                if params.get("task").is_some() {
                    self.send_error(id, -32603, "Server does not support task creation (required for tools/call)");
                    return;
                }
                // Spawn every tool call in its own LocalSet task so long-running elicitations can receive
                // replies from the stdin loop concurrently and cancellations drop only the cancelled reply.
                let state = Rc::clone(&self.state);
                let cancel_key = request_id_key(&id);
                let seq = state.next_call_seq.get();
                state.next_call_seq.set(seq + 1);
                let cancelled = Rc::new(Cell::new(false));
                if let Some(key) = &cancel_key {
                    state.in_flight_calls.borrow_mut().insert(key.clone(), (seq, Rc::clone(&cancelled)));
                }
                let handle = spawn_local(async move {
                    let result = handle_tool_call(Rc::clone(&state), params).await;
                    if let Some(key) = &cancel_key {
                        let mut map = state.in_flight_calls.borrow_mut();
                        if map.get(key).is_some_and(|(s, _)| *s == seq) {
                            map.remove(key);
                        }
                    }
                    if !cancelled.get() && !state.closed.get() {
                        send_result_with(&state, id, result);
                    }
                });
                active_tasks.push(handle);
            }
            _ => {
                self.send_error(id, -32601, "Method not found");
            }
        }
    }

    fn send_result(&self, id: Value, result: Value) {
        if !self.state.closed.get() {
            send_result_with(&self.state, id, result);
        }
    }

    fn send_error(&self, id: Value, code: i64, message: &str) {
        if self.state.closed.get() {
            return;
        }
        let reply = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
        let _ = McpContext(Rc::clone(&self.state)).send_line(&js::stringify(&reply));
    }
}

enum RpcMessage {
    Request { id: Value, method: String, params: Option<Value> },
    Notification { method: String, params: Option<Value> },
    Response { id: Value, result: Value },
    ErrorResponse { id: Option<Value>, code: i64, message: String },
}

fn safe_int(number: f64) -> Option<i64> {
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE_INT).then_some(number as i64)
}

fn is_valid_id(value: &Value) -> bool {
    request_id_key(value).is_some()
}

fn request_id_key(value: &Value) -> Option<RequestIdKey> {
    match value {
        Value::Number(number) => number.as_f64().and_then(safe_int).map(RequestIdKey::Number),
        Value::String(text) => Some(RequestIdKey::Text(text.clone())),
        _ => None,
    }
}

/// SDK 1.30.0 checks `if (!params.requestId) return;` so `0` and `""` do not cancel anything.
fn cancellable_request_id(value: &Value) -> Option<RequestIdKey> {
    request_id_key(value).filter(|_| js::truthy(value))
}

/// JS `Number(id)` coercion used by SDK 1.30.0 when matching server->client response IDs.
fn response_id_as_i64(id: &Value) -> Option<i64> {
    match id {
        Value::Number(_) | Value::String(_) => safe_int(js::number_of(id)),
        _ => None,
    }
}

/// `params` and `result`: an object whose `_meta` fits `RequestMetaSchema` of SDK 1.30.0.
fn is_object_with_valid_meta(value: &Value) -> bool {
    value.is_object()
        && value.get("_meta").is_none_or(|meta| {
            meta.is_object()
                && meta.get("progressToken").is_none_or(is_valid_id)
                && meta.get("io.modelcontextprotocol/related-task").is_none_or(|task| task["taskId"].is_string())
        })
}

fn keys_only(map: &Map<String, Value>, allowed: &[&str]) -> bool {
    map.keys().all(|name| allowed.contains(&name.as_str()))
}

/// Strict parser matching SDK 1.30.0 `JSONRPCMessageSchema`.
fn parse_jsonrpc_message(value: Value) -> Option<RpcMessage> {
    let Value::Object(mut map) = value else {
        return None;
    };
    if map.get("jsonrpc")? != "2.0" {
        return None;
    }

    if map.contains_key("method") {
        let has_id = map.contains_key("id");
        let allowed: &[&str] =
            if has_id { &["jsonrpc", "id", "method", "params"] } else { &["jsonrpc", "method", "params"] };
        if !keys_only(&map, allowed) {
            return None;
        }
        let Value::String(method) = map.shift_remove("method")? else {
            return None;
        };
        let params = map.shift_remove("params");
        // The client gets an error for wrong params of its first request.
        if let Some(p) = &params
            && method != "initialize"
            && !is_object_with_valid_meta(p)
        {
            return None;
        }
        if has_id {
            let id = map.shift_remove("id")?;
            if !is_valid_id(&id) {
                return None;
            }
            return Some(RpcMessage::Request { id, method, params });
        }
        return Some(RpcMessage::Notification { method, params });
    }

    if map.contains_key("result") {
        if !keys_only(&map, &["jsonrpc", "id", "result"]) {
            return None;
        }
        let id = map.shift_remove("id")?;
        if !is_valid_id(&id) {
            return None;
        }
        let result = map.shift_remove("result")?;
        if !is_object_with_valid_meta(&result) {
            return None;
        }
        return Some(RpcMessage::Response { id, result });
    }

    if map.contains_key("error") {
        if !keys_only(&map, &["jsonrpc", "id", "error"]) {
            return None;
        }
        let id = map.shift_remove("id");
        if let Some(id_val) = &id
            && !is_valid_id(id_val)
        {
            return None;
        }
        let error = map.shift_remove("error")?;
        let code = error["code"].as_f64().and_then(safe_int)?;
        let message = error["message"].as_str()?.to_owned();
        return Some(RpcMessage::ErrorResponse { id, code, message });
    }

    None
}

fn send_result_with(state: &Rc<ServerState>, id: Value, result: Value) {
    // Exact SDK 1.30.0 key order: result, jsonrpc, id.
    let reply = json!({ "result": result, "jsonrpc": "2.0", "id": id });
    let _ = McpContext(Rc::clone(state)).send_line(&js::stringify(&reply));
}

fn tool_error_result(message: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}

async fn handle_tool_call(state: Rc<ServerState>, params: Value) -> Value {
    let tool_name = params["name"].as_str().unwrap_or_default();
    let Some(spec) = state.tools.iter().find(|t| t.name == tool_name).cloned() else {
        return tool_error_result(&format!("MCP error -32602: Tool {tool_name} not found"));
    };
    let arguments = params.get("arguments");
    let parsed_args = match validate_tool_args(spec.name, spec.validator, arguments) {
        Ok(args) => args,
        Err(msg) => return tool_error_result(&msg),
    };
    let meta = params.get("_meta").cloned();
    let ctx = McpContext(Rc::clone(&state));
    match (spec.handler)(parsed_args, meta, ctx).await {
        Ok(result) => result.into_json(),
        Err(err) => tool_error_result(&err.to_string()),
    }
}

/// Async stdin reader shared by stdio MCP servers (Codex, agy, mcode).
/// A read error ends input without failing the server.
pub struct StdinReader {
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl StdinReader {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = std::thread::Builder::new().name("asb-mcp-stdin".into()).spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut chunk = vec![0u8; READ_CHUNK_BYTES];
            loop {
                match stdin.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(chunk[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
        Self { rx, buf: Vec::new(), pos: 0 }
    }
}

impl AsyncRead for StdinReader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, dst: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.pos < self.buf.len() {
            let take = (self.buf.len() - self.pos).min(dst.remaining());
            dst.put_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            if self.pos == self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            }
            return Poll::Ready(Ok(()));
        }
        match self.rx.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(Ok(())),
            Poll::Ready(Some(bytes)) => {
                let take = bytes.len().min(dst.remaining());
                dst.put_slice(&bytes[..take]);
                if take < bytes.len() {
                    self.buf = bytes;
                    self.pos = take;
                }
                Poll::Ready(Ok(()))
            }
        }
    }
}

/// Non-blocking stdout writer shared by stdio MCP servers (Codex, agy, mcode).
/// Writes one whole message at a time through `write_stdout` so a full pipe never blocks timers or revives,
/// and a closed pipe ends the process with exit code 1.
pub struct StdoutWriter;

impl AsyncWrite for StdoutWriter {
    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let text = String::from_utf8_lossy(buf);
        write_stdout(&text);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
