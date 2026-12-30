//! Codex app-server WebSocket client over Unix sockets (Windows never reaches the app-server in 1.26.0; D-107).
// On Windows, `open_transport` always returns D-107 before opening a socket, so the frame reader stays unused there.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::platform::Platform;
use asb_core::process::random_uuid;
use indexmap::IndexMap;
use serde_json::json;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::{AbortHandle, spawn_local};
use tokio::time::timeout;

use crate::abort::{AbortController, AbortSignal};
use crate::codex_ipc::{StateCallback, permission_mode, waiting_on_approval};
use crate::delivery::{DeliveryRefused, header_input_id};
use crate::host::{Delivered, DeliveryError, Input, Inputs, LatestInput, LocalFuture, Runtime};
use crate::platform::{check_socket_file, parse_json};
use crate::version::VERSION;
use crate::zod::{self, Field, Schema, TextRule, list_of, text_of};

/// Maximum WebSocket message and frame payload size (128 MiB, no compression).
pub const MAX_APP_SERVER_PAYLOAD: usize = 128 * 1024 * 1024;

/// Default per-request timeout (10 s).
pub const DEFAULT_APP_SERVER_TIMEOUT_MS: u64 = 10_000;

/// Exact Windows connect error text from Bun 1.4.2 (`ws` ignores `createConnection`, D-107).
pub const WINDOWS_APP_SERVER_ERROR: &str =
    "App-server connection failed: WebSocket connection to 'ws://localhost/' failed: Failed to connect";

/// One small function for the Windows D-107 connect failure (no socket or port is ever opened).
pub fn windows_app_server_connect_error() -> AppServerError {
    AppServerError::Coded { code: "ECONNREFUSED".into(), message: WINDOWS_APP_SERVER_ERROR.into() }
}

/// Callback used by `AppServer::observe` to wait for a phone answer to a Codex question card.
pub type WaitForQuestion = Rc<dyn Fn(Lossless, AbortSignal) -> LocalFuture<'static, Option<Lossless>>>;

/// Callback used by `AppServer` to wait for an owner decision on a Codex approval request.
pub type WaitForApproval = Rc<dyn Fn(Lossless, AbortSignal) -> LocalFuture<'static, Option<crate::approval::Decision>>>;

/// Typed error surface for app-server operations (`ThreadUnavailable`, `AppServerDisconnected`, `DeliveryRefused`, coded errors).
#[derive(Debug)]
pub enum AppServerError {
    ThreadUnavailable(String),
    Disconnected(String),
    Refused(DeliveryRefused),
    Coded { code: String, message: String },
    Io(io::Error),
}

impl AppServerError {
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Coded { code, .. } => Some(code.as_str()),
            Self::Io(err) => match err.kind() {
                io::ErrorKind::NotFound => Some("ENOENT"),
                io::ErrorKind::ConnectionRefused => Some("ECONNREFUSED"),
                io::ErrorKind::ConnectionReset => Some("ECONNRESET"),
                io::ErrorKind::BrokenPipe => Some("EPIPE"),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn is_thread_unavailable(&self) -> bool {
        matches!(self, Self::ThreadUnavailable(_))
    }

    pub fn is_disconnected(&self) -> bool {
        matches!(self, Self::Disconnected(_))
    }

    pub fn clone_lossy(&self) -> Self {
        match self {
            Self::ThreadUnavailable(m) => Self::ThreadUnavailable(m.clone()),
            Self::Disconnected(m) => Self::Disconnected(m.clone()),
            Self::Refused(r) => Self::Refused(r.clone()),
            Self::Coded { code, message } => Self::Coded { code: code.clone(), message: message.clone() },
            Self::Io(e) => Self::Io(io::Error::new(e.kind(), e.to_string())),
        }
    }

    pub fn into_io(self) -> io::Error {
        match self {
            Self::Io(err) => err,
            other => io::Error::other(other.to_string()),
        }
    }

    pub fn into_delivery_error(self) -> DeliveryError {
        match self {
            Self::Refused(r) => DeliveryError::Refused(r),
            other => DeliveryError::Failed(other.into_io()),
        }
    }
}

impl fmt::Display for AppServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ThreadUnavailable(m) | Self::Disconnected(m) | Self::Coded { message: m, .. } => f.write_str(m),
            Self::Refused(r) => r.fmt(f),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for AppServerError {}

impl From<io::Error> for AppServerError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<DeliveryRefused> for AppServerError {
    fn from(r: DeliveryRefused) -> Self {
        Self::Refused(r)
    }
}

fn status_schema() -> Schema {
    Schema::Object(vec![
        ("type", Field::Needed(zod::text())),
        ("activeFlags", Field::Optional(Schema::List(zod::text().into(), None, None))),
    ])
}

fn thread_schema() -> Schema {
    Schema::Object(vec![
        ("id", Field::Needed(zod::uuid())),
        ("status", Field::Needed(status_schema())),
        ("canAcceptDirectInput", Field::Optional(Schema::Nullable(Schema::Bool.into()))),
    ])
}

fn permissions_schema() -> Schema {
    Schema::Object(vec![
        ("approvalPolicy", Field::Needed(Schema::Union(vec![zod::text(), Schema::Record(Schema::Unknown.into())]))),
        ("sandboxPolicy", Field::Needed(Schema::Object(vec![("type", Field::Needed(zod::text()))]))),
    ])
}

fn request_id_schema() -> Schema {
    Schema::Union(vec![zod::text(), Schema::Number(vec![])])
}

fn packet_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        let err_obj = Schema::Object(vec![
            ("code", Field::Needed(Schema::Number(vec![]))),
            ("message", Field::Needed(zod::text())),
        ]);
        Schema::Object(vec![
            ("id", Field::Optional(request_id_schema())),
            ("result", Field::Optional(Schema::Unknown)),
            ("error", Field::Optional(err_obj)),
            ("method", Field::Optional(zod::text())),
            ("params", Field::Optional(Schema::Unknown)),
        ])
    });
    &SCHEMA
}

fn question_list_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        let option = Schema::Object(vec![
            ("label", Field::Needed(Schema::Text(vec![TextRule::Min(1), TextRule::Max(200)]))),
            ("description", Field::Needed(Schema::Text(vec![TextRule::Max(1_000)]))),
        ]);
        let question = Schema::Object(vec![
            ("id", Field::Needed(Schema::Text(vec![TextRule::Min(1)]))),
            ("header", Field::Needed(Schema::Text(vec![TextRule::Max(100)]))),
            ("question", Field::Needed(Schema::Text(vec![TextRule::Min(1), TextRule::Max(2_000)]))),
            ("isOther", Field::Needed(Schema::Bool)),
            ("isSecret", Field::Needed(zod::literal(false))),
            ("options", Field::Needed(Schema::List(option.into(), Some(1), Some(8)))),
        ]);
        Schema::Object(vec![("questions", Field::Needed(Schema::List(question.into(), Some(1), Some(4))))])
    });
    &SCHEMA
}

fn page_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        let item = Schema::Object(vec![
            ("id", Field::Needed(zod::text())),
            ("type", Field::Needed(zod::text())),
            ("clientId", Field::Optional(Schema::Nullable(zod::text().into()))),
            ("name", Field::Optional(zod::text())),
            ("namespace", Field::Optional(Schema::Nullable(zod::text().into()))),
            ("output", Field::Optional(Schema::Unknown)),
        ]);
        let entry = Schema::Object(vec![("item", Field::Needed(item))]);
        Schema::Object(vec![
            ("data", Field::Needed(Schema::List(entry.into(), None, None))),
            ("nextCursor", Field::Needed(Schema::Nullable(zod::text().into()))),
        ])
    });
    &SCHEMA
}

fn peer_input_id(output: &str) -> Option<String> {
    static UUID: LazyLock<Schema> = LazyLock::new(zod::uuid);
    static MARKER: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![("inputId", Field::Needed(zod::uuid())), ("content", Field::Needed(zod::text()))])
    });
    if let Some(id) = header_input_id(output)
        && let Some(Lossless::String(u)) = UUID.fit(&Units::from(id.as_str()).into())
    {
        return Some(u.to_string_lossy());
    }
    let parsed = js::read_lossless(output).ok()?;
    let checked = MARKER.fit(&parsed)?;
    text_of(&checked, "inputId")
}

/// Preserves JS Map key identity for `requestId`: number `1` and string `"1"` are distinct keys.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum QuestionId {
    Text(Units),
    Number(u64),
}

impl QuestionId {
    fn from_lossless(v: &Lossless) -> Option<Self> {
        match v {
            Lossless::String(u) => Some(Self::Text(u.clone())),
            Lossless::Number(n) => {
                let normalized = if *n == 0.0 { 0.0 } else { *n };
                Some(Self::Number(normalized.to_bits()))
            }
            _ => None,
        }
    }

    fn to_lossless(&self) -> Lossless {
        match self {
            Self::Text(u) => Lossless::String(u.clone()),
            Self::Number(bits) => Lossless::Number(f64::from_bits(*bits)),
        }
    }
}

/// Formats `String(id)` as JavaScript does for pending request correlation.
fn string_of_id(id: Option<&Lossless>) -> String {
    match id {
        None => "undefined".into(),
        Some(Lossless::String(u)) => u.to_string_lossy(),
        Some(Lossless::Number(_)) => js::stringify_lossless(id.unwrap()),
        Some(other) => js::stringify_lossless(other),
    }
}

type PendingResult = oneshot::Sender<Result<Option<Lossless>, AppServerError>>;
type DisconnectCallback = Rc<dyn Fn(AppServerError)>;

struct QuestionSlot {
    token: u64,
    controller: AbortController,
}

struct Inner {
    path: String,
    platform: Platform,
    thread_id: Option<String>,
    timeout_ms: u64,
    on_disconnect: Option<DisconnectCallback>,
    disconnect_fired: Cell<bool>,
    pending: RefCell<HashMap<String, PendingResult>>,
    mode: RefCell<&'static str>,
    settings_received: Cell<bool>,
    stopped: Cell<bool>,
    close_notify: Rc<Notify>,
    open_now: Cell<bool>,
    disconnect_error: RefCell<Option<AppServerError>>,
    on_state: RefCell<Option<StateCallback>>,
    wait_for_question: RefCell<Option<WaitForQuestion>>,
    wait_for_approval: RefCell<Option<WaitForApproval>>,
    question_waits: RefCell<HashMap<QuestionId, Option<QuestionSlot>>>,
    next_question_token: Cell<u64>,
    refreshing: Cell<bool>,
    dirty: Cell<bool>,
    out_tx: RefCell<Option<mpsc::UnboundedSender<String>>>,
    actor_abort: RefCell<Option<AbortHandle>>,
}

impl Inner {
    fn stop_questions(&self) {
        self.wait_for_question.borrow_mut().take();
        self.wait_for_approval.borrow_mut().take();
        let waits: Vec<_> = self.question_waits.borrow_mut().drain().collect();
        for (_, slot) in waits {
            if let Some(slot) = slot {
                slot.controller.abort();
            }
        }
    }

    /// Rejects ONLY requests that are waiting NOW (a later request waits for its own timeout).
    fn fail(&self, error: &AppServerError) {
        self.stop_questions();
        let waiting: Vec<_> = self.pending.borrow_mut().drain().collect();
        for (_, tx) in waiting {
            let _ = tx.send(Err(error.clone_lossy()));
        }
    }

    fn disconnect(self: &Rc<Self>, error: AppServerError) {
        if self.disconnect_error.borrow().is_none() {
            self.disconnect_error.replace(Some(error.clone_lossy()));
        }
        self.fail(&error);
        self.terminate_socket();
    }

    /// Terminates the socket and schedules `on_socket_closed` asynchronously in its own task
    /// so waiting callers run before disconnect handling.
    fn terminate_socket(self: &Rc<Self>) {
        self.open_now.set(false);
        let _ = self.out_tx.borrow_mut().take();
        if let Some(h) = self.actor_abort.borrow_mut().take() {
            h.abort();
        }
        let this = Rc::clone(self);
        spawn_local(async move {
            this.on_socket_closed();
        });
    }

    fn on_socket_closed(&self) {
        self.open_now.set(false);
        let _ = self.out_tx.borrow_mut().take();
        let err =
            self.disconnect_error.borrow().as_ref().map(AppServerError::clone_lossy).unwrap_or_else(|| {
                AppServerError::Disconnected("App-server disconnected; delivery may be unknown".into())
            });
        self.fail(&err);
        if !self.stopped.get()
            && !self.disconnect_fired.replace(true)
            && let Some(cb) = &self.on_disconnect
        {
            cb(err);
        }
    }

    fn send_json(&self, packet: &Lossless) {
        if let Some(tx) = self.out_tx.borrow().as_ref() {
            let _ = tx.send(js::stringify_lossless(packet));
        }
    }
}

/// WebSocket client for one Codex app-server control socket.
#[derive(Clone)]
pub struct AppServer(Rc<Inner>);

impl AppServer {
    /// Validates `thread_id` (when given) and `check_socket_file(path, platform)`.
    pub fn new(
        path: &str,
        thread_id: Option<&str>,
        on_disconnect: Option<DisconnectCallback>,
        timeout_ms: Option<u64>,
        platform: Platform,
    ) -> Result<Self, AppServerError> {
        if let Some(tid) = thread_id {
            let _ = zod::uuid().parse(Some(&Units::from(tid).into())).map_err(io::Error::from)?;
        }
        check_socket_file(path, platform)?;
        Ok(Self(Rc::new(Inner {
            path: path.to_owned(),
            platform,
            thread_id: thread_id.map(str::to_owned),
            timeout_ms: timeout_ms.unwrap_or(DEFAULT_APP_SERVER_TIMEOUT_MS),
            on_disconnect,
            disconnect_fired: Cell::new(false),
            pending: RefCell::new(HashMap::new()),
            mode: RefCell::new("unknown"),
            settings_received: Cell::new(false),
            stopped: Cell::new(false),
            close_notify: Rc::new(Notify::new()),
            open_now: Cell::new(false),
            disconnect_error: RefCell::new(None),
            on_state: RefCell::new(None),
            wait_for_question: RefCell::new(None),
            wait_for_approval: RefCell::new(None),
            question_waits: RefCell::new(HashMap::new()),
            next_question_token: Cell::new(0),
            refreshing: Cell::new(false),
            dirty: Cell::new(false),
            out_tx: RefCell::new(None),
            actor_abort: RefCell::new(None),
        })))
    }

    async fn open_transport(&self) -> Result<(), AppServerError> {
        #[cfg(unix)]
        if !self.0.platform.is_windows() {
            return unix_ws::connect_and_spawn(self).await;
        }
        // Single D-107 Windows site: never opens any socket or port.
        let err = windows_app_server_connect_error();
        self.0.disconnect_error.replace(Some(err.clone_lossy()));
        self.0.on_socket_closed();
        Err(err)
    }

    /// Connects the WebSocket (5 s deadline) and performs `initialize` + `initialized`.
    pub async fn connect_host(&self) -> Result<(), AppServerError> {
        self.open_transport().await?;
        let init_params = Lossless::from(json!({
            "clientInfo": { "name": "asb-bridge", "version": VERSION.as_str() },
            "capabilities": { "experimentalApi": true }
        }));
        let _ = self.request("initialize", init_params).await?;
        self.0.send_json(&Lossless::from(json!({ "method": "initialized" })));
        Ok(())
    }

    /// Connects to the host and verifies the target thread is loaded and accepts direct input.
    pub async fn connect(&self) -> Result<(), AppServerError> {
        self.connect_host().await?;
        let _ = self.input_thread().await?;
        Ok(())
    }

    /// Sends one JSON-RPC request and awaits its reply up to `timeout_ms` (default 10 s).
    pub async fn request(&self, method: &str, params: Lossless) -> Result<Option<Lossless>, AppServerError> {
        let id = random_uuid();
        let (tx, rx) = oneshot::channel();
        self.0.pending.borrow_mut().insert(id.clone(), tx);

        let mut req_map = IndexMap::new();
        req_map.insert("id".into(), Units::from(id.as_str()).into());
        req_map.insert("method".into(), Units::from(method).into());
        req_map.insert("params".into(), params);

        // Bun's ws.send() does not throw on a closed socket; a request started after fail/close waits for its timeout.
        self.0.send_json(&Lossless::Object(req_map));

        let res = match timeout(Duration::from_millis(self.0.timeout_ms), rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(AppServerError::Disconnected("App-server disconnected; delivery may be unknown".into())),
            Err(_) => {
                Err(AppServerError::Io(io::Error::other("App-server request timed out; delivery may be unknown")))
            }
        };
        self.0.pending.borrow_mut().remove(&id);
        res
    }

    fn thread_id_str(&self) -> Result<&str, AppServerError> {
        self.0.thread_id.as_deref().ok_or_else(|| AppServerError::Io(io::Error::other("Missing threadId")))
    }

    async fn input_thread(&self) -> Result<Lossless, AppServerError> {
        let tid = self.thread_id_str()?;
        let reply = self.request("thread/read", Lossless::from(json!({ "threadId": tid }))).await?;
        static WRAP: LazyLock<Schema> =
            LazyLock::new(|| Schema::Object(vec![("thread", Field::Needed(thread_schema()))]));
        let parsed = WRAP.parse(reply.as_ref()).map_err(io::Error::from)?;
        let thread = parsed.get("thread").unwrap().clone();
        let status_type = thread.get("status").and_then(|s| text_of(s, "type"));
        let can_input = thread.get("canAcceptDirectInput") != Some(&Lossless::Bool(false));
        if text_of(&thread, "id").as_deref() != Some(tid) || status_type.as_deref() == Some("notLoaded") || !can_input {
            return Err(AppServerError::ThreadUnavailable(
                "This app-server does not own a reachable live thread".into(),
            ));
        }
        Ok(thread)
    }

    /// Reads the live runtime status, permission mode, and approval wait flag.
    pub async fn runtime(&self) -> Result<Runtime, AppServerError> {
        let tid = self.thread_id_str()?;
        let reply = self.request("thread/read", Lossless::from(json!({ "threadId": tid }))).await?;
        static WRAP: LazyLock<Schema> =
            LazyLock::new(|| Schema::Object(vec![("thread", Field::Needed(thread_schema()))]));
        let parsed = WRAP.parse(reply.as_ref()).map_err(io::Error::from)?;
        let thread = parsed.get("thread").unwrap();
        let raw_status = thread.get("status").unwrap();
        let status_type = text_of(raw_status, "type");
        if text_of(thread, "id").as_deref() != Some(tid) || status_type.as_deref() == Some("notLoaded") {
            return Err(AppServerError::ThreadUnavailable("The thread is no longer loaded".into()));
        }
        let mut status = match status_type.as_deref() {
            Some("idle") => "idle",
            Some("active") => "busy",
            _ => "unknown",
        };
        if status == "idle" {
            let q = self.request("thread/queue/list", Lossless::from(json!({ "threadId": tid, "limit": 1 }))).await?;
            static QUEUE: LazyLock<Schema> = LazyLock::new(|| {
                Schema::Object(vec![("data", Field::Needed(Schema::List(Schema::Unknown.into(), None, None)))])
            });
            let parsed_q = QUEUE.parse(q.as_ref()).map_err(io::Error::from)?;
            if !list_of(&parsed_q, "data").is_empty() {
                status = "busy";
            }
        }
        Ok(Runtime::with_approval(status, *self.0.mode.borrow(), waiting_on_approval(raw_status)))
    }

    /// Reads the thread working directory.
    pub async fn cwd(&self) -> Result<String, AppServerError> {
        let tid = self.thread_id_str()?;
        let reply = self.request("thread/read", Lossless::from(json!({ "threadId": tid }))).await?;
        static WRAP: LazyLock<Schema> = LazyLock::new(|| {
            Schema::Object(vec![("thread", Field::Needed(Schema::Object(vec![("cwd", Field::Needed(zod::text()))])))])
        });
        let parsed = WRAP.parse(reply.as_ref()).map_err(io::Error::from)?;
        Ok(parsed.get("thread").and_then(|t| text_of(t, "cwd")).unwrap_or_default())
    }

    /// Registers an optional callback for Codex approval requests (`item/commandExecution/requestApproval` and `item/fileChange/requestApproval`).
    pub fn set_wait_for_approval(&self, wait_for_approval: Option<WaitForApproval>) {
        self.0.wait_for_approval.replace(wait_for_approval);
    }

    /// Resumes the thread (without overriding settings), subscribes to state and question events, and refreshes once.
    pub async fn observe(
        &self,
        on_state: StateCallback,
        wait_for_question: Option<WaitForQuestion>,
    ) -> Result<(), AppServerError> {
        let tid = self.thread_id_str()?;
        // Codex can replay an open question as soon as we subscribe.
        self.0.wait_for_question.replace(wait_for_question);
        let reply =
            self.request("thread/resume", Lossless::from(json!({ "threadId": tid, "excludeTurns": true }))).await?;
        static SNAP: LazyLock<Schema> = LazyLock::new(|| {
            Schema::Object(vec![
                ("thread", Field::Needed(thread_schema())),
                (
                    "approvalPolicy",
                    Field::Needed(Schema::Union(vec![zod::text(), Schema::Record(Schema::Unknown.into())])),
                ),
                ("sandbox", Field::Needed(Schema::Object(vec![("type", Field::Needed(zod::text()))]))),
            ])
        });
        let snapshot = SNAP.parse(reply.as_ref()).map_err(io::Error::from)?;
        let thread = snapshot.get("thread").unwrap();
        let status_type = thread.get("status").and_then(|s| text_of(s, "type"));
        let can_input = thread.get("canAcceptDirectInput") != Some(&Lossless::Bool(false));
        if text_of(thread, "id").as_deref() != Some(tid) || status_type.as_deref() == Some("notLoaded") || !can_input {
            return Err(AppServerError::ThreadUnavailable("The resumed thread does not accept direct input".into()));
        }
        if !self.0.settings_received.get() {
            let mut perms = IndexMap::new();
            perms.insert("approvalPolicy".into(), snapshot.get("approvalPolicy").unwrap().clone());
            perms.insert("sandboxPolicy".into(), snapshot.get("sandbox").unwrap().clone());
            self.0.mode.replace(permission_mode(Some(&Lossless::Object(perms))));
        }
        self.0.on_state.replace(Some(on_state));
        self.refresh().await
    }

    async fn refresh(&self) -> Result<(), AppServerError> {
        self.0.dirty.set(true);
        if self.0.refreshing.get() {
            return Ok(());
        }
        self.0.refreshing.set(true);
        let result = async {
            while self.0.dirty.get() && !self.0.stopped.get() {
                self.0.dirty.set(false);
                let rt = self.runtime().await?;
                let cb = self.0.on_state.borrow().clone();
                if let Some(cb) = cb {
                    cb(rt)?;
                }
            }
            Ok(())
        }
        .await;
        self.0.refreshing.set(false);
        result
    }

    /// Reads consumed inputs across descending 100-item pages with loop/cursor protection.
    pub async fn inputs(&self, awaiting: &[String]) -> Result<Inputs, AppServerError> {
        let tid = self.thread_id_str()?;
        let mut pending: HashSet<String> = awaiting.iter().cloned().collect();
        let mut consumed = Vec::new();
        let mut latest: Option<Input> = None;
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();

        loop {
            let req = Lossless::from(json!({
                "threadId": tid,
                "cursor": cursor,
                "limit": 100,
                "sortDirection": "desc"
            }));
            let raw_page = self.request("thread/items/list", req).await?;
            let page = page_schema().parse(raw_page.as_ref()).map_err(io::Error::from)?;
            for entry in list_of(&page, "data") {
                let item = entry.get("item").unwrap();
                let item_type = text_of(item, "type").unwrap_or_default();
                let id = text_of(item, "id").unwrap_or_default();
                let mut input: Option<Input> = None;
                if item_type == "userMessage" {
                    input = Some(Input { id: id.clone(), client_id: text_of(item, "clientId") });
                }
                if item_type == "functionCallOutput" {
                    input = Some(Input { id: id.clone(), client_id: None });
                }
                if item_type == "functionCallOutput"
                    && text_of(item, "name").as_deref() == Some("peer_message")
                    && text_of(item, "namespace").as_deref() == Some("asb_bridge")
                {
                    let client_id = match item.get("output") {
                        Some(Lossless::String(u)) => peer_input_id(&u.to_string_lossy()),
                        _ => None,
                    };
                    let Some(client_id) = client_id else {
                        return Err(AppServerError::Io(io::Error::other("Invalid peer input correlation")));
                    };
                    input = Some(Input { id, client_id: Some(client_id) });
                }
                if let Some(inp) = input {
                    if latest.is_none() {
                        latest = Some(inp.clone());
                    }
                    pending.remove(&inp.id);
                    if let Some(cid) = &inp.client_id {
                        pending.remove(cid);
                    }
                    consumed.push(inp);
                }
            }
            if latest.is_some() && pending.is_empty() {
                break;
            }
            cursor = text_of(&page, "nextCursor").filter(|c| !c.is_empty());
            match &cursor {
                None => break,
                Some(c) => {
                    if !seen.insert(c.clone()) {
                        return Err(AppServerError::Io(io::Error::other("App-server repeated a history cursor")));
                    }
                }
            }
        }
        Ok(Inputs {
            latest: latest.map_or(LatestInput::None, LatestInput::Input),
            consumed,
            lost: Vec::new(),
            withdrawn: Vec::new(),
        })
    }

    /// Submits a peer message (via `toolOutput` `peer_message`) or phone message (via `submit_phone`).
    pub async fn submit(&self, input_id: &str, text: &str, phone: bool) -> Result<Delivered, AppServerError> {
        let _ = zod::uuid().parse(Some(&Units::from(input_id).into())).map_err(io::Error::from)?;
        if phone {
            return self.submit_phone(input_id, text).await;
        }
        let tid = self.thread_id_str()?;
        let params = Lossless::from(json!({
            "threadId": tid,
            "input": [],
            "toolOutput": { "name": "peer_message", "namespace": "asb_bridge", "output": text }
        }));
        let reply = self.request("turn/start", params).await?;
        static TURN: LazyLock<Schema> = LazyLock::new(|| {
            Schema::Object(vec![("turn", Field::Needed(Schema::Object(vec![("id", Field::Needed(zod::uuid()))])))])
        });
        let parsed = TURN.parse(reply.as_ref()).map_err(io::Error::from)?;
        let turn_id = parsed.get("turn").and_then(|t| text_of(t, "id"));
        Ok(Delivered { status: "accepted".into(), turn_id })
    }

    async fn submit_phone(&self, input_id: &str, text: &str) -> Result<Delivered, AppServerError> {
        let tid = self.thread_id_str()?;
        let params = Lossless::from(json!({
            "threadId": tid,
            "input": [{ "type": "text", "text": text, "text_elements": [] }],
            "clientUserMessageId": input_id
        }));
        let mut thread = self.input_thread().await?;
        if thread.get("status").and_then(|s| text_of(s, "type")).as_deref() == Some("active") {
            let turns_reply =
                self.request("thread/turns/list", Lossless::from(json!({ "threadId": tid, "limit": 1 }))).await?;
            static TURNS: LazyLock<Schema> = LazyLock::new(|| {
                let turn =
                    Schema::Object(vec![("id", Field::Needed(zod::uuid())), ("status", Field::Needed(zod::text()))]);
                Schema::Object(vec![("data", Field::Needed(Schema::List(turn.into(), None, None)))])
            });
            let parsed_turns = TURNS.parse(turns_reply.as_ref()).map_err(io::Error::from)?;
            if let Some(turn) = list_of(&parsed_turns, "data").first()
                && text_of(turn, "status").as_deref() == Some("inProgress")
                && let Some(turn_id) = text_of(turn, "id")
            {
                let mut steer_params = match &params {
                    Lossless::Object(map) => map.clone(),
                    _ => unreachable!(),
                };
                steer_params.insert("expectedTurnId".into(), Units::from(turn_id.as_str()).into());
                match self.request("turn/steer", Lossless::Object(steer_params)).await {
                    Ok(reply) => {
                        static STEER: LazyLock<Schema> =
                            LazyLock::new(|| Schema::Object(vec![("turnId", Field::Needed(zod::uuid()))]));
                        let parsed = STEER.parse(reply.as_ref()).map_err(io::Error::from)?;
                        return Ok(Delivered { status: "steered".into(), turn_id: text_of(&parsed, "turnId") });
                    }
                    Err(AppServerError::Refused(ref r)) if r.0 == "App-server -32600: no active turn to steer" => {}
                    Err(err) => return Err(err),
                }
            }
            thread = self.input_thread().await?;
        }
        if thread.get("status").and_then(|s| text_of(s, "type")).as_deref() != Some("idle") {
            return Err(DeliveryRefused("Codex task is not ready for direct input".into()).into());
        }
        let reply = self.request("turn/start", params).await?;
        static TURN: LazyLock<Schema> = LazyLock::new(|| {
            Schema::Object(vec![("turn", Field::Needed(Schema::Object(vec![("id", Field::Needed(zod::uuid()))])))])
        });
        let parsed = TURN.parse(reply.as_ref()).map_err(io::Error::from)?;
        let turn_id = parsed.get("turn").and_then(|t| text_of(t, "id"));
        Ok(Delivered { status: "accepted".into(), turn_id })
    }

    fn handle_message(&self, text: &str) {
        let step: Result<(), AppServerError> = (|| {
            let raw = parse_json(text)?;
            let packet = packet_schema().parse(Some(&raw)).map_err(io::Error::from)?;
            self.read_packet(&packet)
        })();
        if let Err(err) = step {
            self.0.disconnect(err);
        }
    }

    fn read_packet(&self, packet: &Lossless) -> Result<(), AppServerError> {
        if let Some(method) = text_of(packet, "method").filter(|m| !m.is_empty()) {
            static THREAD_FIELD: LazyLock<Schema> =
                LazyLock::new(|| Schema::Object(vec![("threadId", Field::Needed(zod::text()))]));
            let Some(thread_obj) = packet.get("params").and_then(|p| THREAD_FIELD.fit(p)) else {
                return Ok(());
            };
            if text_of(&thread_obj, "threadId").as_deref() != self.0.thread_id.as_deref() {
                return Ok(());
            }
            if let Some(id_val) = packet.get("id") {
                if let Some(qid) = QuestionId::from_lossless(id_val) {
                    if method == "item/tool/requestUserInput" {
                        self.on_question(qid, packet.get("params"));
                    } else if matches!(
                        method.as_str(),
                        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval"
                    ) {
                        self.on_approval(&method, qid, packet.get("params"));
                    }
                }
                return Ok(());
            }
            if method == "serverRequest/resolved"
                && (self.0.wait_for_question.borrow().is_some() || self.0.wait_for_approval.borrow().is_some())
            {
                static RESOLVED: LazyLock<Schema> =
                    LazyLock::new(|| Schema::Object(vec![("requestId", Field::Needed(request_id_schema()))]));
                if let Some(res) = packet.get("params").and_then(|p| RESOLVED.fit(p))
                    && let Some(qid) = res.get("requestId").and_then(QuestionId::from_lossless)
                {
                    let mut map = self.0.question_waits.borrow_mut();
                    if let Some(Some(slot)) = map.get(&qid) {
                        slot.controller.abort();
                    }
                    // Record null sentinel so a replayed question with the same ID is never shown.
                    map.insert(qid, None);
                }
            }
            if method == "thread/closed" {
                self.0.disconnect(AppServerError::ThreadUnavailable("The thread closed".into()));
                return Ok(());
            }
            if method == "thread/settings/updated" {
                static SETTINGS: LazyLock<Schema> =
                    LazyLock::new(|| Schema::Object(vec![("threadSettings", Field::Needed(permissions_schema()))]));
                let parsed = SETTINGS.parse(packet.get("params")).map_err(io::Error::from)?;
                self.0.mode.replace(permission_mode(parsed.get("threadSettings")));
                self.0.settings_received.set(true);
            }
            if self.0.on_state.borrow().is_some()
                && matches!(
                    method.as_str(),
                    "thread/status/changed" | "thread/settings/updated" | "thread/queue/changed" | "item/completed"
                )
            {
                // Set `dirty` synchronously before spawning so an in-flight `observe()` refresh sees it.
                self.0.dirty.set(true);
                if !self.0.refreshing.get() {
                    let srv = self.clone();
                    spawn_local(async move {
                        if let Err(err) = srv.refresh().await {
                            srv.0.disconnect(err);
                        }
                    });
                }
            }
            return Ok(());
        }

        let key = string_of_id(packet.get("id"));
        if let Some(tx) = self.0.pending.borrow_mut().remove(&key) {
            if let Some(err) = packet.get("error") {
                let code = err.get("code").map(js::stringify_lossless).unwrap_or_default();
                let msg = text_of(err, "message").unwrap_or_default();
                let _ = tx.send(Err(DeliveryRefused(format!("App-server {code}: {msg}")).into()));
            } else {
                let _ = tx.send(Ok(packet.get("result").cloned()));
            }
        }
        Ok(())
    }

    fn on_question(&self, qid: QuestionId, params: Option<&Lossless>) {
        let Some(wait_fn) = self.0.wait_for_question.borrow().clone() else {
            return;
        };
        if self.0.question_waits.borrow().contains_key(&qid) {
            return;
        }
        let Some(parsed) = params.and_then(|p| question_list_schema().fit(p)) else {
            return;
        };
        let questions = list_of(&parsed, "questions").to_vec();
        let mut seen_ids = HashSet::with_capacity(questions.len());
        for q in &questions {
            if !seen_ids.insert(text_of(q, "id").unwrap_or_default()) {
                return;
            }
        }
        let token = self.0.next_question_token.get();
        self.0.next_question_token.set(token + 1);
        let controller = AbortController::default();
        let signal = controller.signal();
        self.0.question_waits.borrow_mut().insert(qid.clone(), Some(QuestionSlot { token, controller }));

        let card_items: Vec<Lossless> = questions
            .iter()
            .map(|q| {
                let mut m = IndexMap::new();
                m.insert("header".into(), q.get("header").unwrap().clone());
                m.insert("question".into(), q.get("question").unwrap().clone());
                m.insert("options".into(), q.get("options").unwrap().clone());
                m.insert("allowOther".into(), q.get("isOther").unwrap().clone());
                m.insert("multiSelect".into(), Lossless::Bool(false));
                Lossless::Object(m)
            })
            .collect();
        let card = Lossless::Array(card_items);

        let srv = self.clone();
        spawn_local(async move {
            let reply = wait_fn(card, signal.clone()).await;
            if !signal.is_aborted()
                && srv.0.open_now.get()
                && let Some(Lossless::Array(items)) = reply
                && items.len() == questions.len()
            {
                let mut answer_entries: Vec<(Units, Lossless)> = Vec::with_capacity(questions.len());
                let mut all_valid = true;
                for (q, item) in questions.iter().zip(items.iter()) {
                    let is_other = q.get("isOther") == Some(&Lossless::Bool(true));
                    let options = list_of(q, "options");
                    let selected = list_of(item, "selected");
                    let other = item.get("other");
                    let bad_selected =
                        selected.iter().any(|sel| !options.iter().any(|opt| opt.get("label") == Some(sel)));
                    if bad_selected || (other.is_some() && !is_other) {
                        all_valid = false;
                        break;
                    }
                    let mut values: Vec<Lossless> = selected.to_vec();
                    if let Some(other_val) = other {
                        values.push(other_val.clone());
                    }
                    if values.len() != 1 {
                        all_valid = false;
                        break;
                    }
                    let key = match q.get("id") {
                        Some(Lossless::String(u)) => u.clone(),
                        _ => {
                            all_valid = false;
                            break;
                        }
                    };
                    let mut ans_obj = IndexMap::new();
                    ans_obj.insert("answers".into(), Lossless::Array(values));
                    answer_entries.push((key, Lossless::Object(ans_obj)));
                }
                if all_valid {
                    let mut answers_map = IndexMap::with_capacity(answer_entries.len());
                    for (k, v) in answer_entries {
                        answers_map.insert(k, v);
                    }
                    let mut res_obj = IndexMap::new();
                    res_obj.insert("answers".into(), Lossless::Object(answers_map));
                    let mut frame = IndexMap::new();
                    frame.insert("id".into(), qid.to_lossless());
                    frame.insert("result".into(), Lossless::Object(res_obj));
                    srv.0.send_json(&Lossless::Object(frame));
                }
            }
            // Replace with null sentinel if this slot is still the active controller for qid.
            let mut map = srv.0.question_waits.borrow_mut();
            if map.get(&qid).and_then(|s| s.as_ref()).is_some_and(|s| s.token == token) {
                map.insert(qid, None);
            }
        });
    }

    fn on_approval(&self, method: &str, qid: QuestionId, params: Option<&Lossless>) {
        let Some(wait_fn) = self.0.wait_for_approval.borrow().clone() else {
            return;
        };
        if self.0.question_waits.borrow().contains_key(&qid) {
            return;
        }
        let Some(params) = params.filter(|p| matches!(p, Lossless::Object(_))) else {
            return;
        };
        let is_command = method == "item/commandExecution/requestApproval";
        let display_item = |label: &str, value: &Units, mono: bool| {
            let mut m = IndexMap::new();
            m.insert("label".into(), Units::from(label).into());
            m.insert("text".into(), crate::approval::shown(value, asb_core::requests::MAX_DISPLAY_TEXT).into());
            m.insert("mono".into(), Lossless::Bool(mono));
            Lossless::Object(m)
        };
        let mut display = Vec::new();
        if is_command {
            if let Some(Lossless::String(cmd)) = params.get("command")
                && !cmd.is_empty()
            {
                display.push(display_item("Command", cmd, true));
            }
            if let Some(Lossless::String(cwd)) = params.get("cwd")
                && !cwd.is_empty()
            {
                display.push(display_item("Folder", cwd, true));
            }
        } else if let Some(Lossless::String(root)) = params.get("grantRoot")
            && !root.is_empty()
        {
            display.push(display_item("Folder", root, true));
        }
        if let Some(Lossless::String(reason)) = params.get("reason")
            && !reason.is_empty()
        {
            display.push(display_item("Reason", reason, false));
        }
        if display.is_empty() {
            display.push(display_item(
                "Action",
                &Units::from(if is_command { "Shell command" } else { "File change" }),
                false,
            ));
        }
        let amendment = params
            .get("proposedExecpolicyAmendment")
            .filter(|v| matches!(v, Lossless::Array(items) if !items.is_empty()))
            .cloned();
        let mut card = IndexMap::new();
        card.insert("kind".into(), Units::from("tool").into());
        card.insert(
            "title".into(),
            Units::from(if is_command { "Allow a shell command?" } else { "Allow file changes?" }).into(),
        );
        card.insert("display".into(), Lossless::Array(display));
        card.insert("note".into(), Lossless::Bool(false));
        card.insert("allowAlwaysLabel".into(), Units::from("Always allow").into());

        let token = self.0.next_question_token.get();
        self.0.next_question_token.set(token + 1);
        let controller = AbortController::default();
        let signal = controller.signal();
        self.0.question_waits.borrow_mut().insert(qid.clone(), Some(QuestionSlot { token, controller }));

        let srv = self.clone();
        spawn_local(async move {
            let reply = wait_fn(Lossless::Object(card), signal.clone()).await;
            if !signal.is_aborted()
                && srv.0.open_now.get()
                && let Some(decided) = reply
            {
                let decision_val = match decided {
                    crate::approval::Decision::Allow => Units::from("accept").into(),
                    crate::approval::Decision::AllowAlways => {
                        if let Some(amendment) = amendment {
                            let mut inner = IndexMap::new();
                            inner.insert("execpolicy_amendment".into(), amendment);
                            let mut outer = IndexMap::new();
                            outer.insert("acceptWithExecpolicyAmendment".into(), Lossless::Object(inner));
                            Lossless::Object(outer)
                        } else {
                            Units::from("acceptForSession").into()
                        }
                    }
                    crate::approval::Decision::Deny { .. } => Units::from("decline").into(),
                };
                let mut res_obj = IndexMap::new();
                res_obj.insert("decision".into(), decision_val);
                let mut frame = IndexMap::new();
                frame.insert("id".into(), qid.to_lossless());
                frame.insert("result".into(), Lossless::Object(res_obj));
                srv.0.send_json(&Lossless::Object(frame));
            }
            let mut map = srv.0.question_waits.borrow_mut();
            if map.get(&qid).and_then(|s| s.as_ref()).is_some_and(|s| s.token == token) {
                map.insert(qid, None);
            }
        });
    }

    /// Stops all question waits and immediately terminates the WebSocket without firing `on_disconnect`.
    pub fn close(&self) {
        self.0.stopped.set(true);
        self.0.close_notify.notify_waiters();
        self.0.stop_questions();
        self.0.terminate_socket();
    }
}

/// Runs one operation against a fresh app-server connection and closes it on exit.
pub async fn with_app_server<T, F, Fut>(
    path: &str,
    thread_id: &str,
    operation: F,
    timeout_ms: Option<u64>,
    platform: Platform,
) -> Result<T, AppServerError>
where
    F: FnOnce(AppServer) -> Fut,
    Fut: std::future::Future<Output = Result<T, AppServerError>>,
{
    let server = AppServer::new(path, Some(thread_id), None, timeout_ms, platform)?;
    let result = async {
        server.connect().await?;
        operation(server.clone()).await
    }
    .await;
    server.close();
    result
}

/// Initializes the app-server host and lists all loaded thread UUIDs.
pub async fn loaded_app_server_threads(path: &str, platform: Platform) -> Result<HashSet<String>, AppServerError> {
    let server = AppServer::new(path, None, None, None, platform)?;
    let result = async {
        server.connect_host().await?;
        let raw = server.request("thread/loaded/list", Lossless::Object(IndexMap::new())).await?;
        static PAGE: LazyLock<Schema> = LazyLock::new(|| {
            Schema::Object(vec![
                ("data", Field::Needed(Schema::List(zod::uuid().into(), None, None))),
                ("nextCursor", Field::Optional(Schema::Nullable(zod::text().into()))),
            ])
        });
        let page = PAGE.parse(raw.as_ref()).map_err(io::Error::from)?;
        if text_of(&page, "nextCursor").is_some_and(|c| !c.is_empty()) {
            return Err(AppServerError::Io(io::Error::other("App-server returned a partial loaded-thread list")));
        }
        let ids = list_of(&page, "data")
            .iter()
            .filter_map(|v| match v {
                Lossless::String(u) => Some(u.to_string_lossy()),
                _ => None,
            })
            .collect();
        Ok(ids)
    }
    .await;
    server.close();
    result
}

#[cfg(unix)]
mod unix_ws {
    use std::io::{self, ErrorKind, Read, Write};
    use std::time::Duration;

    use asb_core::runtime_text::{ABORTED, bun};
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use sha1::{Digest as _, Sha1};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, Interest};
    use tokio::net::UnixStream;
    use tokio::sync::mpsc;
    use tokio::task::spawn_local;
    use tokio::time::timeout;
    use tungstenite::protocol::{Role, WebSocketConfig};
    use tungstenite::{Error as WsError, Message, WebSocket};

    use super::{AppServer, AppServerError, MAX_APP_SERVER_PAYLOAD};

    const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    const MAX_HANDSHAKE_HEADERS: usize = 128;
    const MAX_HANDSHAKE_BYTES: usize = 256 * 1024;

    struct AsyncUnixIo(UnixStream);

    impl Read for AsyncUnixIo {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.try_read(buf)
        }
    }

    impl Write for AsyncUnixIo {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.try_write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn connect_error_href(href: &str, reason: &str) -> AppServerError {
        AppServerError::Coded {
            code: "ECONNREFUSED".into(),
            message: format!("App-server connection failed: WebSocket connection to '{href}' failed: {reason}"),
        }
    }

    fn connect_error(path: &str, reason: &str) -> AppServerError {
        connect_error_href(&format!("ws+unix://{path}:/"), reason)
    }

    fn percent_encode(out: &mut String, text: &str, should_encode: impl Fn(u8) -> bool) {
        for &b in text.as_bytes() {
            if should_encode(b) {
                out.push('%');
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            } else {
                out.push(b as char);
            }
        }
    }

    /// Formats `ws+unix://<path>:/` as WHATWG non-special URL parsing does in Bun, and checks whether
    /// URL parsing rejects (`#` fragment) or alters the socket path (spaces, non-ASCII, controls, `?`, `:`, etc.).
    fn format_ws_unix_href(path: &str) -> (String, bool, bool) {
        let cleaned: String = path.chars().filter(|&c| !matches!(c, '\t' | '\n' | '\r')).collect();
        let raw = format!("{cleaned}:/");
        let (before_hash, fragment) = match raw.split_once('#') {
            Some((a, b)) => (a, Some(b)),
            None => (raw.as_str(), None),
        };
        let (path_part, query_part) = match before_hash.split_once('?') {
            Some((a, b)) => (a, Some(b)),
            None => (before_hash, None),
        };
        let mut href = String::from("ws+unix://");
        percent_encode(&mut href, path_part, |b| {
            b <= 0x1F || b >= 0x7F || matches!(b, b' ' | b'"' | b'<' | b'>' | b'^' | b'`' | b'{' | b'}')
        });
        if let Some(q) = query_part {
            href.push('?');
            percent_encode(&mut href, q, |b| b <= 0x1F || b >= 0x7F || matches!(b, b' ' | b'"' | b'#' | b'<' | b'>'));
        }
        if let Some(f) = fragment {
            href.push('#');
            percent_encode(&mut href, f, |b| b <= 0x1F || b >= 0x7F || matches!(b, b' ' | b'"' | b'<' | b'>' | b'`'));
        }
        let has_fragment = fragment.is_some();
        let path_changed = query_part.is_some()
            || path.contains(':')
            || cleaned != path
            || path
                .bytes()
                .any(|b| b <= 0x1F || b >= 0x7F || matches!(b, b' ' | b'"' | b'<' | b'>' | b'^' | b'`' | b'{' | b'}'));
        (href, has_fragment, path_changed)
    }

    pub(super) async fn connect_and_spawn(server: &AppServer) -> Result<(), AppServerError> {
        let path = server.0.path.clone();
        let (href, has_fragment, path_changed) = format_ws_unix_href(&path);
        if has_fragment {
            return Err(AppServerError::Io(io::Error::other(format!("URL has fragment component {href}"))));
        }
        if server.0.stopped.get() {
            return Err(AppServerError::Disconnected("App-server disconnected; delivery may be unknown".into()));
        }
        if path_changed {
            let err = connect_error_href(&href, "Failed to connect");
            server.0.disconnect_error.replace(Some(err.clone_lossy()));
            server.0.on_socket_closed();
            return Err(err);
        }
        let notify = std::rc::Rc::clone(&server.0.close_notify);
        let ws = tokio::select! {
            biased;
            _ = notify.notified() => {
                return Err(AppServerError::Disconnected("App-server disconnected; delivery may be unknown".into()));
            }
            ws_res = timeout(Duration::from_secs(5), do_handshake(&path)) => {
                match ws_res {
                    Ok(Ok(ws)) => ws,
                    Ok(Err(err)) => {
                        server.0.disconnect_error.replace(Some(err.clone_lossy()));
                        server.0.on_socket_closed();
                        return Err(err);
                    }
                    Err(_) => {
                        // Connect timeout matches `once(socket, 'open', { signal: AbortSignal.timeout(5000) })`:
                        // ABORT_ERR with no `on_disconnect`.
                        return Err(AppServerError::Coded { code: ABORTED.code.into(), message: ABORTED.message.into() });
                    }
                }
            }
        };
        if server.0.stopped.get() {
            drop(ws);
            return Err(AppServerError::Disconnected("App-server disconnected; delivery may be unknown".into()));
        }
        server.0.open_now.set(true);

        let (out_tx, out_rx) = mpsc::unbounded_channel();
        server.0.out_tx.replace(Some(out_tx));

        let srv = server.clone();
        let handle = spawn_local(run_ws_actor(srv, ws, out_rx)).abort_handle();
        server.0.actor_abort.replace(Some(handle));
        Ok(())
    }

    async fn do_handshake(path: &str) -> Result<WebSocket<AsyncUnixIo>, AppServerError> {
        let std_stream = bun::connect(path).map_err(|_| connect_error(path, "Failed to connect"))?;
        std_stream.set_nonblocking(true).map_err(|_| connect_error(path, "Failed to connect"))?;
        let mut stream = UnixStream::from_std(std_stream).map_err(|_| connect_error(path, "Failed to connect"))?;
        let ready = stream.ready(Interest::WRITABLE).await.map_err(|_| connect_error(path, "Failed to connect"))?;
        if ready.is_write_closed() {
            return Err(connect_error(path, "Connection ended"));
        }

        let mut key_bytes = [0u8; 16];
        getrandom::fill(&mut key_bytes).map_err(|_| connect_error(path, "Failed to connect"))?;
        let sec_key = BASE64.encode(key_bytes);

        let request = format!(
            "GET / HTTP/1.1\r\n\
             Host: localhost\r\n\
             Connection: Upgrade\r\n\
             Upgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: {sec_key}\r\n\
             \r\n"
        );
        stream.write_all(request.as_bytes()).await.map_err(|_| connect_error(path, "Connection ended"))?;

        let mut buf = Vec::with_capacity(1024);
        let mut chunk = [0u8; 4096];
        let head_len = loop {
            let n = stream.read(&mut chunk).await.map_err(|_| connect_error(path, "Connection ended"))?;
            if n == 0 {
                return Err(connect_error(path, "Connection ended"));
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > MAX_HANDSHAKE_BYTES {
                return Err(connect_error(path, "Invalid response"));
            }

            let mut headers = [httparse::EMPTY_HEADER; MAX_HANDSHAKE_HEADERS];
            let mut resp = httparse::Response::new(&mut headers);
            match resp.parse(&buf) {
                Ok(httparse::Status::Partial) => continue,
                Ok(httparse::Status::Complete(len)) => {
                    if resp.code != Some(101) {
                        return Err(connect_error(path, "Expected 101 status code"));
                    }
                    let mut upgrade: Option<String> = None;
                    let mut connection: Option<String> = None;
                    let mut accept: Option<String> = None;
                    for h in resp.headers.iter() {
                        let val = std::str::from_utf8(h.value).map_err(|_| connect_error(path, "Invalid response"))?;
                        if h.name.eq_ignore_ascii_case("sec-websocket-extensions") {
                            return Err(connect_error(path, "Invalid response"));
                        } else if h.name.eq_ignore_ascii_case("upgrade") {
                            upgrade = Some(val.trim().to_owned());
                        } else if h.name.eq_ignore_ascii_case("connection") {
                            connection = Some(val.trim().to_owned());
                        } else if h.name.eq_ignore_ascii_case("sec-websocket-accept") {
                            accept = Some(val.trim().to_owned());
                        }
                    }

                    // Exact Bun 1.4.2 validation order.
                    let Some(upgrade) = upgrade else {
                        return Err(connect_error(path, "Missing upgrade header"));
                    };
                    let Some(connection) = connection else {
                        return Err(connect_error(path, "Missing connection header"));
                    };
                    let Some(accept) = accept.filter(|a| !a.is_empty()) else {
                        return Err(connect_error(path, "Missing websocket accept header"));
                    };
                    let has_upgrade_token = connection.split(',').any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"));
                    if !has_upgrade_token {
                        return Err(connect_error(path, "Invalid connection header"));
                    }
                    if !upgrade.eq_ignore_ascii_case("websocket") {
                        return Err(connect_error(path, "Invalid upgrade header"));
                    }
                    let mut sha = Sha1::new();
                    sha.update(sec_key.as_bytes());
                    sha.update(WS_GUID.as_bytes());
                    let expected_accept = BASE64.encode(sha.finalize());
                    if accept != expected_accept {
                        return Err(connect_error(path, "Mismatch websocket accept header"));
                    }
                    break len;
                }
                Err(_) => return Err(connect_error(path, "Invalid response")),
            }
        };

        let rest = buf.split_off(head_len);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_APP_SERVER_PAYLOAD))
            .max_frame_size(Some(MAX_APP_SERVER_PAYLOAD));
        Ok(WebSocket::from_partially_read(AsyncUnixIo(stream), rest, Role::Client, Some(config)))
    }

    async fn flush_best_effort(ws: &mut WebSocket<AsyncUnixIo>) {
        let _ = timeout(Duration::from_millis(100), async {
            loop {
                match ws.flush() {
                    Ok(()) => return,
                    Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {
                        if ws.get_ref().0.writable().await.is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            }
        })
        .await;
    }

    enum ReadOutcome {
        NeedMore,
        Close,
        Disconnecting,
    }

    fn flush_outgoing(
        ws: &mut WebSocket<AsyncUnixIo>,
        out_rx: &mut mpsc::UnboundedReceiver<String>,
        need_flush: &mut bool,
    ) -> bool {
        while !*need_flush {
            match out_rx.try_recv() {
                Ok(text) => match ws.write(Message::text(text)) {
                    Ok(()) => match ws.flush() {
                        Ok(()) => *need_flush = false,
                        Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => *need_flush = true,
                        Err(_) => return false,
                    },
                    Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => *need_flush = true,
                    Err(_) => return false,
                },
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => return false,
            }
        }
        true
    }

    async fn drain_readable(
        srv: &AppServer,
        ws: &mut WebSocket<AsyncUnixIo>,
        out_rx: &mut mpsc::UnboundedReceiver<String>,
        need_flush: &mut bool,
    ) -> ReadOutcome {
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => {
                    srv.handle_message(text.as_str());
                    if !srv.0.open_now.get() {
                        return ReadOutcome::Disconnecting;
                    }
                    // Let the waiting caller run between two messages and before EOF/close,
                    // then flush any request it queued before reading the next frame.
                    tokio::task::yield_now().await;
                    if !srv.0.open_now.get() {
                        return ReadOutcome::Disconnecting;
                    }
                    if !flush_outgoing(ws, out_rx, need_flush) {
                        return ReadOutcome::Close;
                    }
                }
                Ok(Message::Binary(bytes)) => {
                    let text = String::from_utf8_lossy(&bytes);
                    srv.handle_message(&text);
                    if !srv.0.open_now.get() {
                        return ReadOutcome::Disconnecting;
                    }
                    tokio::task::yield_now().await;
                    if !srv.0.open_now.get() {
                        return ReadOutcome::Disconnecting;
                    }
                    if !flush_outgoing(ws, out_rx, need_flush) {
                        return ReadOutcome::Close;
                    }
                }
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => match ws.flush() {
                    Ok(()) => *need_flush = false,
                    Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => *need_flush = true,
                    Err(_) => return ReadOutcome::Close,
                },
                Ok(Message::Close(frame)) => {
                    // Bun echoes code 1000 for an empty Close frame, and echoes code+reason otherwise.
                    // For an empty Close frame, tungstenite queues an empty reply internally without
                    // writing it yet, so write a masked Close(1000) frame directly before closing.
                    if frame.is_none() {
                        let mut mask = [0u8; 4];
                        let _ = getrandom::fill(&mut mask);
                        let reply = [0x88, 0x82, mask[0], mask[1], mask[2], mask[3], 0x03 ^ mask[0], 0xe8 ^ mask[1]];
                        let _ = timeout(Duration::from_millis(100), ws.get_mut().0.write_all(&reply)).await;
                    } else {
                        flush_best_effort(ws).await;
                    }
                    return ReadOutcome::Close;
                }
                Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => return ReadOutcome::NeedMore,
                Err(_) => return ReadOutcome::Close,
            }
        }
    }

    async fn run_ws_actor(srv: AppServer, mut ws: WebSocket<AsyncUnixIo>, mut out_rx: mpsc::UnboundedReceiver<String>) {
        let mut need_flush = false;

        // Read any early WebSocket frame bytes that arrived in the same packet as the HTTP 101 response.
        match drain_readable(&srv, &mut ws, &mut out_rx, &mut need_flush).await {
            ReadOutcome::NeedMore => {}
            ReadOutcome::Close => {
                srv.0.on_socket_closed();
                return;
            }
            ReadOutcome::Disconnecting => return,
        }

        loop {
            tokio::select! {
                biased;
                msg = out_rx.recv(), if !need_flush => {
                    let Some(text) = msg else { break };
                    match ws.write(Message::text(text)) {
                        Ok(()) => match ws.flush() {
                            Ok(()) => need_flush = false,
                            Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => need_flush = true,
                            Err(_) => break,
                        },
                        Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => need_flush = true,
                        Err(_) => break,
                    }
                }
                writable = ws.get_ref().0.writable(), if need_flush => {
                    if writable.is_err() {
                        break;
                    }
                    match ws.flush() {
                        Ok(()) => need_flush = false,
                        Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(_) => break,
                    }
                }
                readable = ws.get_ref().0.readable() => {
                    if readable.is_err() {
                        break;
                    }
                    match drain_readable(&srv, &mut ws, &mut out_rx, &mut need_flush).await {
                        ReadOutcome::NeedMore => {}
                        ReadOutcome::Close => break,
                        ReadOutcome::Disconnecting => return,
                    }
                }
            }
        }
        srv.0.on_socket_closed();
    }
}
