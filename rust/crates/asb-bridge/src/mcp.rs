//! Lightweight newline-delimited JSON-RPC MCP server over stdio matching
//! `@modelcontextprotocol/sdk` 1.30.0 and `zod` 4.6.4 byte-for-byte.
//! Shared by the Codex (`server.ts`), agy (`agy.ts`), and mcode (`mcode.ts`) servers.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{self, Read as _};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::LazyLock;
use std::task::{Context, Poll};
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::path::is_absolute;
use asb_core::runtime_text::bun;
use indexmap::IndexMap;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::spawn_local;

use crate::host::LocalFuture;
use crate::peer::MAX_LINE_LENGTH;
use crate::tools::{LIST_SESSIONS_INPUT, SEND_MESSAGE_INPUT};
use crate::version::VERSION;
use crate::zod::{self, Field, Schema, TextRule, ZodError, text_of};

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
    /// Stdin reached normal EOF. For Codex, `on_close` is NOT invoked here (BRC-010).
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
    Json(Lossless),
    /// `{"content":[]}`
    Empty,
}

impl ToolResult {
    /// Builds a `ToolResult::Json` from a `serde_json::Value`.
    pub fn value(value: Value) -> Self {
        Self::Json(Lossless::from(value))
    }

    fn into_lossless(self) -> Lossless {
        match self {
            Self::Json(value) => object([(
                "content",
                Lossless::Array(vec![object([
                    ("type", Units::from("text").into()),
                    ("text", Units::from(js::stringify_lossless(&value).as_str()).into()),
                ])]),
            )]),
            Self::Empty => object([("content", Lossless::Array(Vec::new()))]),
        }
    }
}

/// Answer returned by `McpContext::elicit_form`.
#[derive(Clone, Debug, PartialEq)]
pub struct ElicitAnswer {
    pub action: String,
    pub content: Option<Lossless>,
}

/// Tool call handler function type.
pub type ToolHandler =
    Rc<dyn Fn(Lossless, Option<Lossless>, McpContext) -> LocalFuture<'static, io::Result<ToolResult>>>;

/// One registered MCP tool with its advertised JSON Schema and runtime zod validator.
#[derive(Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema_json: Lossless,
    pub validator: &'static Schema,
    pub annotations: Option<Lossless>,
    pub meta: Option<Lossless>,
    pub handler: ToolHandler,
}

impl ToolSpec {
    fn to_listed(&self) -> Lossless {
        let mut map = IndexMap::new();
        map.insert("name".into(), Units::from(self.name).into());
        map.insert("description".into(), Units::from(self.description).into());
        map.insert("inputSchema".into(), self.input_schema_json.clone());
        if let Some(annotations) = &self.annotations {
            map.insert("annotations".into(), annotations.clone());
        }
        map.insert("execution".into(), Lossless::from(json!({ "taskSupport": "forbidden" })));
        if let Some(meta) = &self.meta {
            map.insert("_meta".into(), meta.clone());
        }
        Lossless::Object(map)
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

/// Extracts and validates the Codex caller thread UUID from `_meta` (BRC-033..BRC-036).
///
/// Order:
/// 1. `x-codex-turn-metadata` (object or JSON string) with valid UUID `thread_id`.
/// 2. `_meta.threadId` if present and non-null (a non-UUID fails immediately without fallback).
/// 3. `_meta.thread_id`.
pub fn caller_thread(meta: Option<&Lossless>) -> Result<String, ZodError> {
    static TURN: LazyLock<Schema> = LazyLock::new(|| Schema::Object(vec![("thread_id", Field::Needed(zod::uuid()))]));
    static UUID_SCHEMA: LazyLock<Schema> = LazyLock::new(zod::uuid);

    if let Some(meta_obj) = meta {
        if let Some(raw_turn) = meta_obj.get("x-codex-turn-metadata") {
            let parsed_turn = match raw_turn {
                Lossless::String(text) => js::read_lossless(&text.to_string_lossy()).ok(),
                other => Some(other.clone()),
            };
            if let Some(turn_val) = parsed_turn
                && let Some(checked) = TURN.fit(&turn_val)
                && let Some(id) = text_of(&checked, "thread_id")
            {
                return Ok(id);
            }
        }
        let candidate = match meta_obj.get("threadId") {
            Some(Lossless::Null) | None => meta_obj.get("thread_id"),
            Some(other) => Some(other),
        };
        let checked = UUID_SCHEMA.parse(candidate)?;
        return match checked {
            Lossless::String(units) => Ok(units.to_string_lossy()),
            _ => unreachable!("uuid schema returns string"),
        };
    }
    let _ = UUID_SCHEMA.parse(None)?;
    unreachable!("uuid schema rejects undefined")
}

/// Validates tool arguments against `schema` and formats any `ZodError` in exact MCP SDK 1.30.0 text.
pub fn validate_tool_args(tool_name: &str, schema: &Schema, arguments: Option<&Lossless>) -> Result<Lossless, String> {
    schema.parse(arguments).map_err(|err| format_mcp_zod_error(tool_name, &err))
}

/// Formats a `ZodError` matching `@modelcontextprotocol/sdk` 1.30.0 `formatZodError`.
pub fn format_mcp_zod_error(tool_name: &str, error: &ZodError) -> String {
    let prefix = format!("MCP error -32602: Input validation error: Invalid arguments for tool {tool_name}: ");
    if error.is_thrown() {
        return format!("{prefix}{error}");
    }
    let details: Vec<String> = error
        .issues()
        .map(|(path, message)| {
            if path.is_empty() {
                message.to_owned()
            } else {
                let path_str: Vec<String> = path
                    .iter()
                    .map(|segment| match segment {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect();
                format!("{message} at {}", path_str.join("."))
            }
        })
        .collect();
    format!("{prefix}{}", details.join("\n"))
}

/// Shared schema for `session_start`: `{ cwd: z.string().refine(isAbsolute) }`.
pub fn session_start_validator() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![("cwd", Field::Needed(Schema::Text(vec![TextRule::Refine(is_absolute)])))])
    });
    &SCHEMA
}

/// Shared validator for `list_sessions`: `{ nameContains?: z.string().min(1).max(128) }`.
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

/// Shared validator for `inbox`: `{ view: z.enum(['policy', 'held']) }`.
pub fn inbox_validator() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> =
        LazyLock::new(|| Schema::Object(vec![("view", Field::Needed(zod::one_of(&["policy", "held"])))]));
    &SCHEMA
}

/// Advertised JSON Schema for `session_start`.
pub fn session_start_schema_json() -> Lossless {
    Lossless::from(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": { "cwd": { "type": "string" } },
        "required": ["cwd"]
    }))
}

/// Advertised JSON Schema for `list_sessions`.
pub fn list_sessions_schema_json() -> Lossless {
    Lossless::from(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": { "nameContains": { "type": "string", "minLength": 1, "maxLength": 128 } }
    }))
}

/// Advertised JSON Schema for `send_message`.
pub fn send_message_schema_json() -> Lossless {
    Lossless::from(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "sessionId": { "type": "string" },
            "reference": { "type": "string" },
            "text": { "type": "string", "minLength": 1, "maxLength": MAX_LINE_LENGTH },
            "notify_when_idle": { "default": false, "type": "boolean" }
        }
    }))
}

/// Advertised JSON Schema for `status`.
pub fn status_schema_json() -> Lossless {
    Lossless::from(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {}
    }))
}

/// Advertised JSON Schema for `inbox`.
pub fn inbox_schema_json() -> Lossless {
    Lossless::from(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "view": { "type": "string", "enum": ["policy", "held"] }
        },
        "required": ["view"]
    }))
}

/// Policy elicitation schema with optional `enumNames`.
pub fn inbox_policy_schema(enum_names: Option<&[&str]>) -> Lossless {
    let mut policy = json!({
        "type": "string",
        "title": "Inbox",
        "enum": ["default", "accept", "hold", "refuse"]
    });
    if let Some(names) = enum_names {
        policy.as_object_mut().unwrap().insert("enumNames".into(), json!(names));
    }
    Lossless::from(json!({
        "type": "object",
        "properties": { "policy": policy },
        "required": ["policy"]
    }))
}

/// Policy elicitation schema used by Codex (`server.ts`, includes `enumNames`).
pub fn codex_inbox_policy_schema() -> Lossless {
    inbox_policy_schema(Some(&CODEX_POLICY_ENUM_NAMES))
}

/// Policy elicitation schema used by agy and mcode (without `enumNames`).
pub fn simple_inbox_policy_schema() -> Lossless {
    inbox_policy_schema(None)
}

/// Exact tool metadata constants for Codex (`server.ts`), agy (`agy.ts`), and mcode (`mcode.ts`).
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
pub fn annotations_readonly() -> Lossless {
    Lossless::from(json!({ "readOnlyHint": true, "openWorldHint": false }))
}

pub fn annotations_open_world(open: bool) -> Lossless {
    Lossless::from(json!({ "openWorldHint": open }))
}

pub fn hidden_ui_meta() -> Lossless {
    Lossless::from(json!({ "ui": { "visibility": [] } }))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RequestIdKey {
    Number(i64),
    Text(Units),
}

type PendingReply = oneshot::Sender<Result<Lossless, (i64, String)>>;
type InFlightCall = (u64, Rc<Cell<bool>>);

struct ServerState {
    config: ServerConfig,
    tools: Vec<ToolSpec>,
    client_capabilities: RefCell<Option<Lossless>>,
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
    pub fn client_capabilities(&self) -> Option<Lossless> {
        self.0.client_capabilities.borrow().clone()
    }

    /// True if the client advertised `elicitation` capability (any non-null object).
    pub fn has_elicitation_capability(&self) -> bool {
        self.0
            .client_capabilities
            .borrow()
            .as_ref()
            .and_then(|caps| caps.get("elicitation"))
            .is_some_and(|elicit| matches!(elicit, Lossless::Object(_)))
    }

    /// True if the client supports form elicitation (SDK 1.30.0 rule: `elicitation.form` is present
    /// or `elicitation` is an empty object `{}`).
    pub fn supports_form_elicitation(&self) -> bool {
        let caps = self.0.client_capabilities.borrow();
        let Some(Lossless::Object(elicit)) = caps.as_ref().and_then(|c| c.get("elicitation")) else {
            return false;
        };
        elicit.contains_key(&Units::from("form")) || elicit.is_empty()
    }

    /// Sends one `elicitation/create` form request, waits up to `config.elicit_timeout` (default 60 s),
    /// validates the reply with `ElicitResultSchema`, and checks `accept` content against `requested_schema`.
    pub async fn elicit_form(&self, message: &str, requested_schema: Lossless) -> io::Result<ElicitAnswer> {
        if !self.supports_form_elicitation() {
            return Err(io::Error::other("Client does not support form elicitation."));
        }
        let id = self.0.next_request_id.get();
        self.0.next_request_id.set(id + 1);
        let (tx, rx) = oneshot::channel();
        self.0.pending_requests.borrow_mut().insert(id, tx);

        let request = object([
            ("method", Units::from("elicitation/create").into()),
            (
                "params",
                object([
                    ("mode", Units::from("form").into()),
                    ("message", Units::from(message).into()),
                    ("requestedSchema", requested_schema.clone()),
                ]),
            ),
            ("jsonrpc", Units::from("2.0").into()),
            ("id", Lossless::Number(id as f64)),
        ]);
        self.send_line(&js::stringify_lossless(&request))?;

        let timeout = self.0.config.elicit_timeout;
        let response = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => {
                self.0.pending_requests.borrow_mut().remove(&id);
                return Err(io::Error::other("Connection closed"));
            }
            Err(_) => {
                self.0.pending_requests.borrow_mut().remove(&id);
                let cancel = object([
                    ("jsonrpc", Units::from("2.0").into()),
                    ("method", Units::from("notifications/cancelled").into()),
                    (
                        "params",
                        object([
                            ("requestId", Lossless::Number(id as f64)),
                            ("reason", Units::from("McpError: MCP error -32001: Request timed out").into()),
                        ]),
                    ),
                ]);
                let _ = self.send_line(&js::stringify_lossless(&cancel));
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

/// Validates an `elicitation/create` reply against SDK 1.30.0 `ElicitResultSchema`.
fn parse_elicit_result(result: &Lossless) -> io::Result<(String, Option<Lossless>)> {
    let mut issues = Vec::new();
    let action = match result.get("action") {
        Some(Lossless::String(u)) if matches!(u.to_string_lossy().as_str(), "accept" | "decline" | "cancel") => {
            Some(u.to_string_lossy())
        }
        _ => {
            issues.push(json!({
                "code": "invalid_value",
                "values": ["accept", "decline", "cancel"],
                "path": ["action"],
                "message": "Invalid option: expected one of \"accept\"|\"decline\"|\"cancel\""
            }));
            None
        }
    };

    let content = match result.get("content") {
        None | Some(Lossless::Null) => None,
        Some(Lossless::Object(map)) => {
            for (k, v) in map {
                if let Some(issue) = validate_elicit_content_value(&k.to_string_lossy(), v) {
                    issues.push(issue);
                }
            }
            Some(Lossless::Object(map.clone()))
        }
        Some(other) => {
            issues.push(invalid_type_issue("record", &["content"], lossless_type_name(other)));
            None
        }
    };

    if !issues.is_empty() {
        return Err(io::Error::other(serde_json::to_string_pretty(&issues).unwrap()));
    }
    Ok((action.unwrap(), content))
}

fn validate_elicit_content_value(key: &str, value: &Lossless) -> Option<Value> {
    match value {
        Lossless::String(_) | Lossless::Number(_) | Lossless::Bool(_) => None,
        Lossless::Array(items) => {
            let mut item_errors = Vec::new();
            for (idx, item) in items.iter().enumerate() {
                if !matches!(item, Lossless::String(_)) {
                    item_errors.push(json!({
                        "expected": "string",
                        "code": "invalid_type",
                        "path": [idx],
                        "message": format!("Invalid input: expected string, received {}", lossless_type_name(item))
                    }));
                }
            }
            if item_errors.is_empty() {
                None
            } else {
                Some(json!({
                    "code": "invalid_union",
                    "errors": [
                        [invalid_type_issue("string", &[], "array")],
                        [invalid_type_issue("number", &[], "array")],
                        [invalid_type_issue("boolean", &[], "array")],
                        item_errors
                    ],
                    "path": ["content", key],
                    "message": "Invalid input"
                }))
            }
        }
        other => {
            let got = lossless_type_name(other);
            Some(json!({
                "code": "invalid_union",
                "errors": [
                    [invalid_type_issue("string", &[], got)],
                    [invalid_type_issue("number", &[], got)],
                    [invalid_type_issue("boolean", &[], got)],
                    [invalid_type_issue("array", &[], got)]
                ],
                "path": ["content", key],
                "message": "Invalid input"
            }))
        }
    }
}

/// Validates elicitation `accept` content against `requestedSchema` using SDK 1.30.0 (Ajv `allErrors`) wording.
fn validate_elicitation_content(content: &Lossless, schema: &Lossless) -> io::Result<()> {
    let Lossless::Object(map) = content else {
        return Err(io::Error::other(
            "MCP error -32602: Elicitation response content does not match requested schema: data must be object",
        ));
    };
    let mut errors = Vec::new();
    if let Some(Lossless::Array(required)) = schema.get("required") {
        for item in required {
            if let Lossless::String(req_name) = item
                && !map.contains_key(req_name)
            {
                let name = req_name.to_string_lossy();
                errors.push(format!("data must have required property '{name}'"));
            }
        }
    }
    if let Some(Lossless::Object(props)) = schema.get("properties") {
        for (prop_key, prop_schema) in props {
            let Some(val) = map.get(prop_key) else { continue };
            let prop_name = prop_key.to_string_lossy();
            if let Some(expected_type) = text_of(prop_schema, "type") {
                let type_ok = match expected_type.as_str() {
                    "string" => matches!(val, Lossless::String(_)),
                    "boolean" => matches!(val, Lossless::Bool(_)),
                    "number" => matches!(val, Lossless::Number(_)),
                    "integer" => matches!(val, Lossless::Number(n) if n.fract() == 0.0),
                    _ => true,
                };
                if !type_ok {
                    errors.push(format!("data/{prop_name} must be {expected_type}"));
                }
            }
            if let Some(Lossless::Array(allowed)) = prop_schema.get("enum")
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
        // dialog waits for its timeout, as in 1.26.0. After a close or an overflow there is no reply.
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
        let Ok(parsed) = js::read_lossless(line) else {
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
                    && matches!(params.get("reason"), None | Some(Lossless::String(_)))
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
        id: Lossless,
        method: &str,
        params: Option<Lossless>,
        active_tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    ) {
        match method {
            "initialize" => {
                let issues = validate_initialize_params(params.as_ref());
                if !issues.is_empty() {
                    self.send_error(id, -32603, &serde_json::to_string_pretty(&issues).unwrap());
                    return;
                }
                let params = params.unwrap();
                if let Some(caps) = params.get("capabilities") {
                    self.state.client_capabilities.replace(Some(caps.clone()));
                }
                let requested = text_of(&params, "protocolVersion");
                let negotiated = requested
                    .as_deref()
                    .filter(|v| KNOWN_PROTOCOL_VERSIONS.contains(v))
                    .unwrap_or(LATEST_PROTOCOL_VERSION);
                let result = object([
                    ("protocolVersion", Units::from(negotiated).into()),
                    ("capabilities", Lossless::from(json!({ "tools": { "listChanged": true } }))),
                    (
                        "serverInfo",
                        object([
                            ("name", Units::from(self.state.config.name).into()),
                            ("version", Units::from(self.state.config.version.as_str()).into()),
                        ]),
                    ),
                    ("instructions", Units::from(self.state.config.instructions).into()),
                ]);
                self.send_result(id, result);
            }
            "ping" => {
                self.send_result(id, object([]));
            }
            "tools/list" => {
                if let Some(p) = params.as_ref()
                    && let Some(cursor) = p.get("cursor")
                    && !matches!(cursor, Lossless::String(_))
                {
                    let issues = vec![invalid_type_issue("string", &["params", "cursor"], lossless_type_name(cursor))];
                    self.send_error(id, -32603, &serde_json::to_string_pretty(&issues).unwrap());
                    return;
                }
                let tools: Vec<Lossless> = self.state.tools.iter().map(ToolSpec::to_listed).collect();
                self.send_result(id, object([("tools", Lossless::Array(tools))]));
            }
            "tools/call" => {
                let issues = validate_tools_call_params(params.as_ref());
                if !issues.is_empty() {
                    self.send_error(id, -32603, &serde_json::to_string_pretty(&issues).unwrap());
                    return;
                }
                let params = params.unwrap();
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

    fn send_result(&self, id: Lossless, result: Lossless) {
        if !self.state.closed.get() {
            send_result_with(&self.state, id, result);
        }
    }

    fn send_error(&self, id: Lossless, code: i64, message: &str) {
        if self.state.closed.get() {
            return;
        }
        let reply = object([
            ("jsonrpc", Units::from("2.0").into()),
            ("id", id),
            ("error", object([("code", Lossless::Number(code as f64)), ("message", Units::from(message).into())])),
        ]);
        let _ = McpContext(Rc::clone(&self.state)).send_line(&js::stringify_lossless(&reply));
    }
}

enum RpcMessage {
    Request { id: Lossless, method: String, params: Option<Lossless> },
    Notification { method: String, params: Option<Lossless> },
    Response { id: Lossless, result: Lossless },
    ErrorResponse { id: Option<Lossless>, code: i64, message: String },
}

fn is_safe_int(n: f64) -> Option<i64> {
    (n.is_finite() && n.fract() == 0.0 && (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(&n)).then_some(n as i64)
}

fn is_valid_id(value: &Lossless) -> bool {
    match value {
        Lossless::String(_) => true,
        Lossless::Number(n) => is_safe_int(*n).is_some(),
        _ => false,
    }
}

fn request_id_key(value: &Lossless) -> Option<RequestIdKey> {
    match value {
        Lossless::Number(n) => is_safe_int(*n).map(RequestIdKey::Number),
        Lossless::String(u) => Some(RequestIdKey::Text(u.clone())),
        _ => None,
    }
}

/// SDK 1.30.0 checks `if (!params.requestId) return;` so `0` and `""` do not cancel anything.
fn cancellable_request_id(value: &Lossless) -> Option<RequestIdKey> {
    match value {
        Lossless::Number(n) => is_safe_int(*n).filter(|&i| i != 0).map(RequestIdKey::Number),
        Lossless::String(u) if !u.is_empty() => Some(RequestIdKey::Text(u.clone())),
        _ => None,
    }
}

/// JS `Number(id)` coercion used by SDK 1.30.0 when matching server->client response IDs.
fn response_id_as_i64(id: &Lossless) -> Option<i64> {
    match id {
        Lossless::Number(n) => is_safe_int(*n),
        Lossless::String(u) => {
            let trimmed = u.to_string_lossy();
            let trimmed = trimmed.trim();
            if trimmed.is_empty() {
                return Some(0);
            }
            trimmed.parse::<f64>().ok().and_then(is_safe_int)
        }
        _ => None,
    }
}

/// `params` and `result`: an object whose `_meta` fits `RequestMetaSchema` of SDK 1.30.0.
fn is_object_with_valid_meta(value: &Lossless) -> bool {
    let Lossless::Object(_) = value else {
        return false;
    };
    let Some(meta) = value.get("_meta") else {
        return true;
    };
    matches!(meta, Lossless::Object(_))
        && meta.get("progressToken").is_none_or(is_valid_id)
        && meta.get("io.modelcontextprotocol/related-task").is_none_or(|task| text_of(task, "taskId").is_some())
}

fn keys_only(map: &IndexMap<Units, Lossless>, allowed: &[&str]) -> bool {
    map.keys().all(|k| {
        let name = k.to_string_lossy();
        allowed.contains(&name.as_str())
    })
}

/// Strict parser matching SDK 1.30.0 `JSONRPCMessageSchema`.
fn parse_jsonrpc_message(value: Lossless) -> Option<RpcMessage> {
    let Lossless::Object(mut map) = value else {
        return None;
    };
    let jsonrpc = map.get(&Units::from("jsonrpc"))?;
    if !matches!(jsonrpc, Lossless::String(u) if u.to_string_lossy() == "2.0") {
        return None;
    }

    if map.contains_key(&Units::from("method")) {
        let has_id = map.contains_key(&Units::from("id"));
        let allowed: &[&str] =
            if has_id { &["jsonrpc", "id", "method", "params"] } else { &["jsonrpc", "method", "params"] };
        if !keys_only(&map, allowed) {
            return None;
        }
        let Lossless::String(method_u) = map.swap_remove(&Units::from("method"))? else {
            return None;
        };
        let params = map.swap_remove(&Units::from("params"));
        if let Some(p) = &params
            && !is_object_with_valid_meta(p)
        {
            return None;
        }
        let method = method_u.to_string_lossy();
        if has_id {
            let id = map.swap_remove(&Units::from("id"))?;
            if !is_valid_id(&id) {
                return None;
            }
            return Some(RpcMessage::Request { id, method, params });
        }
        return Some(RpcMessage::Notification { method, params });
    }

    if map.contains_key(&Units::from("result")) {
        if !keys_only(&map, &["jsonrpc", "id", "result"]) {
            return None;
        }
        let id = map.swap_remove(&Units::from("id"))?;
        if !is_valid_id(&id) {
            return None;
        }
        let result = map.swap_remove(&Units::from("result"))?;
        if !is_object_with_valid_meta(&result) {
            return None;
        }
        return Some(RpcMessage::Response { id, result });
    }

    if map.contains_key(&Units::from("error")) {
        if !keys_only(&map, &["jsonrpc", "id", "error"]) {
            return None;
        }
        let id = map.swap_remove(&Units::from("id"));
        if let Some(id_val) = &id
            && !is_valid_id(id_val)
        {
            return None;
        }
        let Lossless::Object(err_map) = map.swap_remove(&Units::from("error"))? else {
            return None;
        };
        let code = match err_map.get(&Units::from("code")) {
            Some(Lossless::Number(n)) => is_safe_int(*n)?,
            _ => return None,
        };
        let message = match err_map.get(&Units::from("message")) {
            Some(Lossless::String(u)) => u.to_string_lossy(),
            _ => return None,
        };
        return Some(RpcMessage::ErrorResponse { id, code, message });
    }

    None
}

fn lossless_type_name(value: &Lossless) -> &'static str {
    match value {
        Lossless::Null => "null",
        Lossless::Bool(_) => "boolean",
        Lossless::Number(_) => "number",
        Lossless::String(_) => "string",
        Lossless::Array(_) => "array",
        Lossless::Object(_) => "object",
    }
}

fn invalid_type_issue(expected: &str, path: &[&str], received: &str) -> Value {
    json!({
        "expected": expected,
        "code": "invalid_type",
        "path": path,
        "message": format!("Invalid input: expected {expected}, received {received}")
    })
}

fn validate_tools_call_params(params: Option<&Lossless>) -> Vec<Value> {
    let Some(Lossless::Object(p)) = params else {
        return vec![invalid_type_issue("object", &["params"], "undefined")];
    };
    let mut issues = Vec::new();
    match p.get(&Units::from("task")) {
        None => {}
        Some(task @ Lossless::Object(_)) => {
            if let Some(ttl) = task.get("ttl")
                && !matches!(ttl, Lossless::Number(_))
            {
                issues.push(invalid_type_issue("number", &["params", "task", "ttl"], lossless_type_name(ttl)));
            }
        }
        Some(task) => issues.push(invalid_type_issue("object", &["params", "task"], lossless_type_name(task))),
    }
    match p.get(&Units::from("name")) {
        Some(Lossless::String(_)) => {}
        Some(other) => issues.push(invalid_type_issue("string", &["params", "name"], lossless_type_name(other))),
        None => issues.push(invalid_type_issue("string", &["params", "name"], "undefined")),
    }
    if let Some(args) = p.get(&Units::from("arguments"))
        && !matches!(args, Lossless::Object(_))
    {
        issues.push(invalid_type_issue("record", &["params", "arguments"], lossless_type_name(args)));
    }
    issues
}

struct InitValidator {
    issues: Vec<Value>,
    path: Vec<Value>,
}

impl InitValidator {
    fn new() -> Self {
        Self { issues: Vec::new(), path: vec![json!("params")] }
    }

    fn push_type(&mut self, expected: &str, received: &str) {
        self.issues.push(json!({
            "expected": expected,
            "code": "invalid_type",
            "path": self.path,
            "message": format!("Invalid input: expected {expected}, received {received}")
        }));
    }

    fn push_custom(&mut self) {
        self.issues.push(json!({
            "code": "custom",
            "path": self.path,
            "message": "Invalid input"
        }));
    }

    fn in_field(&mut self, key: &str, f: impl FnOnce(&mut Self)) {
        self.path.push(json!(key));
        f(self);
        self.path.pop();
    }

    fn in_index(&mut self, idx: usize, f: impl FnOnce(&mut Self)) {
        self.path.push(json!(idx));
        f(self);
        self.path.pop();
    }

    fn req_str(&mut self, map: &IndexMap<Units, Lossless>, key: &str) {
        self.in_field(key, |v| match map.get(&Units::from(key)) {
            Some(Lossless::String(_)) => {}
            Some(other) => v.push_type("string", lossless_type_name(other)),
            None => v.push_type("string", "undefined"),
        });
    }

    fn opt_str(&mut self, map: &IndexMap<Units, Lossless>, key: &str) {
        if let Some(val) = map.get(&Units::from(key))
            && !matches!(val, Lossless::String(_))
        {
            self.in_field(key, |v| v.push_type("string", lossless_type_name(val)));
        }
    }

    fn opt_bool(&mut self, map: &IndexMap<Units, Lossless>, key: &str) {
        if let Some(val) = map.get(&Units::from(key))
            && !matches!(val, Lossless::Bool(_))
        {
            self.in_field(key, |v| v.push_type("boolean", lossless_type_name(val)));
        }
    }

    /// `AssertObjectSchema`: accepts objects and arrays (`typeof v === 'object' && v !== null`).
    fn opt_assert_object(&mut self, map: &IndexMap<Units, Lossless>, key: &str) {
        if let Some(val) = map.get(&Units::from(key))
            && !matches!(val, Lossless::Object(_) | Lossless::Array(_))
        {
            self.in_field(key, Self::push_custom);
        }
    }

    fn opt_object(
        &mut self,
        map: &IndexMap<Units, Lossless>,
        key: &str,
        f: impl FnOnce(&mut Self, &IndexMap<Units, Lossless>),
    ) {
        if let Some(val) = map.get(&Units::from(key)) {
            self.in_field(key, |v| match val {
                Lossless::Object(inner) => f(v, inner),
                other => v.push_type("object", lossless_type_name(other)),
            });
        }
    }

    fn opt_record_of_assert_objects(&mut self, map: &IndexMap<Units, Lossless>, key: &str) {
        if let Some(val) = map.get(&Units::from(key)) {
            self.in_field(key, |v| match val {
                Lossless::Object(rec) => {
                    for (rk, rv) in rec {
                        if !matches!(rv, Lossless::Object(_) | Lossless::Array(_)) {
                            v.in_field(&rk.to_string_lossy(), Self::push_custom);
                        }
                    }
                }
                other => v.push_type("record", lossless_type_name(other)),
            });
        }
    }
}

fn validate_initialize_params(params: Option<&Lossless>) -> Vec<Value> {
    let Some(Lossless::Object(p)) = params else {
        return vec![invalid_type_issue("object", &["params"], "undefined")];
    };
    let mut v = InitValidator::new();
    v.req_str(p, "protocolVersion");
    v.in_field("capabilities", |v| match p.get(&Units::from("capabilities")) {
        Some(Lossless::Object(caps)) => {
            v.opt_record_of_assert_objects(caps, "experimental");
            v.opt_object(caps, "sampling", |v, s| {
                v.opt_assert_object(s, "context");
                v.opt_assert_object(s, "tools");
            });
            if let Some(elicit) = caps.get(&Units::from("elicitation")) {
                v.in_field("elicitation", |v| match elicit {
                    Lossless::Object(e) if e.is_empty() => {}
                    Lossless::Object(e) => {
                        if let Some(form) = e.get(&Units::from("form")) {
                            v.in_field("form", |v| match form {
                                Lossless::Object(f) => v.opt_bool(f, "applyDefaults"),
                                other => {
                                    let got = lossless_type_name(other);
                                    v.push_type("object", got);
                                    v.push_type("record", got);
                                }
                            });
                        }
                        v.opt_assert_object(e, "url");
                    }
                    other => {
                        let got = lossless_type_name(other);
                        v.push_type("object", got);
                        v.push_type("record", got);
                    }
                });
            }
            v.opt_object(caps, "roots", |v, r| v.opt_bool(r, "listChanged"));
            v.opt_object(caps, "tasks", |v, t| {
                v.opt_assert_object(t, "list");
                v.opt_assert_object(t, "cancel");
                v.opt_object(t, "requests", |v, req| {
                    v.opt_object(req, "sampling", |v, s| v.opt_assert_object(s, "createMessage"));
                    v.opt_object(req, "elicitation", |v, e| v.opt_assert_object(e, "create"));
                });
            });
            v.opt_record_of_assert_objects(caps, "extensions");
        }
        Some(other) => v.push_type("object", lossless_type_name(other)),
        None => v.push_type("object", "undefined"),
    });
    v.in_field("clientInfo", |v| match p.get(&Units::from("clientInfo")) {
        Some(Lossless::Object(ci)) => {
            v.req_str(ci, "name");
            v.opt_str(ci, "title");
            if let Some(icons) = ci.get(&Units::from("icons")) {
                v.in_field("icons", |v| match icons {
                    Lossless::Array(items) => {
                        for (idx, item) in items.iter().enumerate() {
                            v.in_index(idx, |v| match item {
                                Lossless::Object(icon) => {
                                    v.req_str(icon, "src");
                                    v.opt_str(icon, "mimeType");
                                    if let Some(sizes) = icon.get(&Units::from("sizes")) {
                                        v.in_field("sizes", |v| match sizes {
                                            Lossless::Array(arr) => {
                                                for (j, elem) in arr.iter().enumerate() {
                                                    if !matches!(elem, Lossless::String(_)) {
                                                        v.in_index(j, |v| {
                                                            v.push_type("string", lossless_type_name(elem));
                                                        });
                                                    }
                                                }
                                            }
                                            other => v.push_type("array", lossless_type_name(other)),
                                        });
                                    }
                                    if let Some(theme) = icon.get(&Units::from("theme"))
                                        && !matches!(theme, Lossless::String(u) if matches!(u.to_string_lossy().as_str(), "light" | "dark"))
                                    {
                                        v.in_field("theme", |v| {
                                            v.issues.push(json!({
                                                "code": "invalid_value",
                                                "values": ["light", "dark"],
                                                "path": v.path,
                                                "message": "Invalid option: expected one of \"light\"|\"dark\""
                                            }));
                                        });
                                    }
                                }
                                other => v.push_type("object", lossless_type_name(other)),
                            });
                        }
                    }
                    other => v.push_type("array", lossless_type_name(other)),
                });
            }
            v.req_str(ci, "version");
            v.opt_str(ci, "websiteUrl");
            v.opt_str(ci, "description");
        }
        Some(other) => v.push_type("object", lossless_type_name(other)),
        None => v.push_type("object", "undefined"),
    });
    v.issues
}

fn send_result_with(state: &Rc<ServerState>, id: Lossless, result: Lossless) {
    // Exact SDK 1.30.0 key order: result, jsonrpc, id.
    let reply = object([("result", result), ("jsonrpc", Units::from("2.0").into()), ("id", id)]);
    let _ = McpContext(Rc::clone(state)).send_line(&js::stringify_lossless(&reply));
}

fn tool_error_result(message: &str) -> Lossless {
    object([
        (
            "content",
            Lossless::Array(vec![object([
                ("type", Units::from("text").into()),
                ("text", Units::from(message).into()),
            ])]),
        ),
        ("isError", Lossless::Bool(true)),
    ])
}

async fn handle_tool_call(state: Rc<ServerState>, params: Lossless) -> Lossless {
    let tool_name = text_of(&params, "name").unwrap_or_default();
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
        Ok(result) => result.into_lossless(),
        Err(err) => tool_error_result(&err.to_string()),
    }
}

fn object<const N: usize>(entries: [(&str, Lossless); N]) -> Lossless {
    Lossless::Object(entries.into_iter().map(|(k, v)| (Units::from(k), v)).collect())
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
/// Writes one whole message at a time through `bun::write_stdout` so a full pipe never blocks timers or revives,
/// and a closed pipe ends the process with exit code 1.
pub struct StdoutWriter;

impl AsyncWrite for StdoutWriter {
    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let text = String::from_utf8_lossy(buf);
        bun::write_stdout(&text);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
