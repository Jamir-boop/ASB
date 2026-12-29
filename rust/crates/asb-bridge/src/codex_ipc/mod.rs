//! Codex desktop IPC at `$CODEX_HOME/ipc/ipc.sock` (or `\\.\pipe\codex-ipc` on Windows).
//! Stream payloads are pinned to version 11.

pub mod inputs;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::platform::Platform;
use asb_core::process::random_uuid;
use asb_core::runtime_text::ABORTED;
use indexmap::IndexMap;
use serde_json::json;
use tokio::sync::{Notify, oneshot};
use tokio::task::{AbortHandle, spawn_local};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use crate::codex_ipc::inputs::{Inputs, desktop_inputs};
use crate::delivery::DeliveryRefused;
use crate::host::{Delivered, DeliveryError, Runtime};
use crate::platform::{CODEX_PIPE, check_socket, parse_json};
use crate::sockets::{self, ClientConnection, call_error};

/// Chunk read size for Desktop IPC (512 KiB).
const DESKTOP_READ_BYTES: usize = 512 * 1024;
use crate::zod::{self, Field, Schema, TextRule, list_of, text_of};

/// Maximum framed Desktop IPC payload size (256 MiB).
pub const MAX_DESKTOP_FRAME_BYTES: usize = 256 * 1024 * 1024;

/// Default Desktop IPC request timeout (15 s).
pub const DEFAULT_DESKTOP_TIMEOUT_MS: u64 = 15_000;

/// Callback invoked when observed Desktop runtime state changes.
pub type StateCallback = Rc<dyn Fn(Runtime) -> io::Result<()>>;

fn status_schema() -> Schema {
    Schema::Object(vec![
        ("type", Field::Needed(zod::text())),
        ("activeFlags", Field::Optional(Schema::List(zod::text().into(), None, None))),
    ])
}

fn current_permissions_schema() -> Schema {
    Schema::Object(vec![
        ("approvalPolicy", Field::Needed(Schema::Union(vec![zod::text(), Schema::Record(Schema::Unknown.into())]))),
        ("sandboxPolicy", Field::Optional(Schema::Object(vec![("type", Field::Needed(zod::text()))]))),
    ])
}

fn packet_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![
            ("type", Field::Needed(zod::text())),
            ("requestId", Field::Optional(zod::text())),
            ("sourceClientId", Field::Optional(zod::text())),
            ("handledByClientId", Field::Optional(zod::text())),
            ("resultType", Field::Optional(zod::one_of(&["success", "error"]))),
            ("result", Field::Optional(Schema::Unknown)),
            ("error", Field::Optional(zod::text())),
            ("method", Field::Optional(zod::text())),
            ("version", Field::Optional(Schema::Number(vec![]))),
            ("params", Field::Optional(Schema::Unknown)),
        ])
    });
    &SCHEMA
}

fn snapshot_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![
            ("cwd", Field::Needed(Schema::Text(vec![TextRule::Min(1)]))),
            ("threadRuntimeStatus", Field::Needed(status_schema())),
            ("turns", Field::Optional(Schema::Unknown)),
            ("turnHistory", Field::Optional(Schema::Unknown)),
            ("currentPermissions", Field::Optional(current_permissions_schema())),
        ])
    });
    &SCHEMA
}

fn accepted_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        let with_turn =
            Schema::Object(vec![("turn", Field::Needed(Schema::Object(vec![("id", Field::Needed(zod::uuid()))])))]);
        let with_turn_id = Schema::Object(vec![("turnId", Field::Needed(zod::uuid()))]);
        Schema::Object(vec![("result", Field::Needed(Schema::Union(vec![with_turn, with_turn_id])))])
    });
    &SCHEMA
}

fn stream_params_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        let segment = Schema::Union(vec![zod::text(), Schema::Number(vec![])]);
        let patch = Schema::Object(vec![
            ("path", Field::Needed(Schema::List(segment.into(), None, None))),
            ("value", Field::Optional(Schema::Unknown)),
        ]);
        let change = Schema::Object(vec![
            ("type", Field::Needed(zod::text())),
            ("conversationState", Field::Optional(Schema::Unknown)),
            ("patches", Field::Optional(Schema::List(patch.into(), None, None))),
        ]);
        Schema::Object(vec![("conversationId", Field::Needed(zod::text())), ("change", Field::Needed(change))])
    });
    &SCHEMA
}

/// True while the active Codex turn reports `activeFlags` containing `waitingOnApproval`.
pub fn waiting_on_approval(status: &Lossless) -> bool {
    if text_of(status, "type").as_deref() != Some("active") {
        return false;
    }
    list_of(status, "activeFlags")
        .iter()
        .any(|flag| matches!(flag, Lossless::String(u) if u.to_string_lossy() == "waitingOnApproval"))
}

/// Maps Codex `currentPermissions` (approvalPolicy + sandboxPolicy) to `prompting`, `bypass`, or `unknown`.
pub fn permission_mode(permissions: Option<&Lossless>) -> &'static str {
    let Some(permissions) = permissions else {
        return "unknown";
    };
    let is_never =
        matches!(permissions.get("approvalPolicy"), Some(Lossless::String(u)) if u.to_string_lossy() == "never");
    if !is_never {
        return "prompting";
    }
    let sandbox = permissions.get("sandboxPolicy").and_then(|s| text_of(s, "type"));
    match sandbox.as_deref() {
        Some("dangerFullAccess") => "bypass",
        Some("workspaceWrite" | "readOnly" | "externalSandbox") => "prompting",
        _ => "unknown",
    }
}

fn clone_error(err: &DeliveryError) -> DeliveryError {
    match err {
        DeliveryError::Refused(r) => DeliveryError::Refused(r.clone()),
        DeliveryError::Failed(e) => DeliveryError::Failed(io::Error::new(e.kind(), e.to_string())),
    }
}

fn aborted_error() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, ABORTED.message)
}

#[cfg(unix)]
mod io_split {
    use std::io;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

    use crate::sockets::ClientConnection;

    pub type ReadEnd = OwnedReadHalf;
    pub type WriteEnd = OwnedWriteHalf;

    pub fn split_conn(stream: ClientConnection) -> (ReadEnd, WriteEnd) {
        stream.into_split()
    }

    pub fn try_write_end(w: &WriteEnd, buf: &[u8]) -> io::Result<usize> {
        w.try_write(buf)
    }

    pub async fn writable_end(w: &WriteEnd) -> io::Result<()> {
        w.writable().await
    }

    pub async fn shutdown_end(w: &mut WriteEnd) {
        let _ = w.shutdown().await;
    }

    pub async fn read_end(r: &mut ReadEnd, buf: &mut [u8]) -> io::Result<usize> {
        r.read(buf).await
    }
}

#[cfg(windows)]
mod io_split {
    use std::io;
    use std::rc::Rc;

    use crate::sockets::ClientConnection;

    pub type ReadEnd = Rc<ClientConnection>;
    pub type WriteEnd = Rc<ClientConnection>;

    pub fn split_conn(stream: ClientConnection) -> (ReadEnd, WriteEnd) {
        let rc = Rc::new(stream);
        (Rc::clone(&rc), rc)
    }

    pub fn try_write_end(w: &WriteEnd, buf: &[u8]) -> io::Result<usize> {
        w.try_write(buf)
    }

    pub async fn writable_end(w: &WriteEnd) -> io::Result<()> {
        w.writable().await
    }

    pub async fn shutdown_end(_w: &mut WriteEnd) {}

    pub async fn read_end(r: &mut ReadEnd, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            r.readable().await?;
            match r.try_read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                other => return other,
            }
        }
    }
}

enum OutMsg {
    Bytes(Vec<u8>, usize),
    End,
}

type PendingPacket = oneshot::Sender<Result<Lossless, DeliveryError>>;
type SnapshotWaiter = oneshot::Sender<Result<Lossless, DeliveryError>>;

struct Inner {
    path: String,
    thread_id: String,
    timeout_ms: u64,
    on_disconnect: Option<Rc<dyn Fn()>>,
    disconnect_fired: Cell<bool>,
    client_id: RefCell<String>,
    owner_id: RefCell<Option<String>>,
    pending: RefCell<HashMap<String, PendingPacket>>,
    /// `Some(Some(tx))` while waiting, `Some(None)` after resolved in same chunk until `snapshot()` clears it.
    snapshot_result: RefCell<Option<Option<SnapshotWaiter>>>,
    /// Replaced snapshot senders kept alive until their own timeout fires.
    orphaned_snapshots: RefCell<Vec<SnapshotWaiter>>,
    on_state: RefCell<Option<StateCallback>>,
    observed: RefCell<Option<Runtime>>,
    refreshing: Cell<bool>,
    dirty: Cell<bool>,
    destroyed: Cell<bool>,
    write_ended: Cell<bool>,
    writer: RefCell<Option<io_split::WriteEnd>>,
    write_queue: RefCell<VecDeque<OutMsg>>,
    write_notify: Rc<Notify>,
    read_abort: RefCell<Option<AbortHandle>>,
    write_abort: RefCell<Option<AbortHandle>>,
}

impl Inner {
    fn fail(&self, error: &DeliveryError) {
        let pending: Vec<_> = self.pending.borrow_mut().drain().collect();
        for (_, tx) in pending {
            let _ = tx.send(Err(clone_error(error)));
        }
        if let Some(tx) = self.snapshot_result.borrow_mut().as_mut().and_then(Option::take) {
            let _ = tx.send(Err(clone_error(error)));
        }
    }

    fn fire_disconnect(&self) {
        if !self.disconnect_fired.replace(true)
            && let Some(cb) = &self.on_disconnect
        {
            cb();
        }
    }

    fn destroy(self: &Rc<Self>, error: Option<DeliveryError>) {
        if let Some(err) = &error {
            self.fail(err);
        }
        if self.destroyed.replace(true) {
            return;
        }
        if let Some(h) = self.read_abort.borrow_mut().take() {
            h.abort();
        }
        if let Some(h) = self.write_abort.borrow_mut().take() {
            h.abort();
        }
        self.write_queue.borrow_mut().clear();
        let _ = self.writer.borrow_mut().take();
        self.fail(&DeliveryError::Failed(io::Error::other("Desktop IPC disconnected; delivery may be unknown")));
        let this = Rc::clone(self);
        spawn_local(async move {
            this.fire_disconnect();
        });
    }

    fn write_packet(self: &Rc<Self>, packet: &Lossless) -> Result<(), DeliveryError> {
        if self.destroyed.get() || self.write_ended.get() {
            return Err(DeliveryError::Failed(io::Error::other("Desktop IPC is closed")));
        }
        let body = js::stringify_lossless(packet);
        let body_bytes = body.as_bytes();
        let len = u32::try_from(body_bytes.len())
            .map_err(|_| DeliveryError::Failed(io::Error::other("Desktop IPC frame too large")))?;
        let mut frame = Vec::with_capacity(4 + body_bytes.len());
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(body_bytes);

        let queue_empty = self.write_queue.borrow().is_empty();
        if queue_empty {
            let attempt = {
                let guard = self.writer.borrow();
                let Some(w) = guard.as_ref() else {
                    return Err(DeliveryError::Failed(io::Error::other("Desktop IPC is closed")));
                };
                io_split::try_write_end(w, &frame)
            };
            match attempt {
                Ok(n) if n == frame.len() => return Ok(()),
                Ok(n) => {
                    self.write_queue.borrow_mut().push_back(OutMsg::Bytes(frame, n));
                    self.write_notify.notify_one();
                    return Ok(());
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    self.write_queue.borrow_mut().push_back(OutMsg::Bytes(frame, 0));
                    self.write_notify.notify_one();
                    return Ok(());
                }
                Err(err) => {
                    let wrapped = DeliveryError::Failed(call_error("write", &err));
                    self.destroy(Some(clone_error(&wrapped)));
                    return Err(wrapped);
                }
            }
        }
        self.write_queue.borrow_mut().push_back(OutMsg::Bytes(frame, 0));
        self.write_notify.notify_one();
        Ok(())
    }

    fn follow(self: &Rc<Self>, following: bool) -> Result<(), DeliveryError> {
        let target_ids = match self.owner_id.borrow().as_ref() {
            Some(owner) => json!([owner]),
            None => json!([null]),
        };
        let packet = Lossless::from(json!({
            "type": "broadcast",
            "method": "thread-stream-following-changed",
            "version": 1,
            "sourceClientId": *self.client_id.borrow(),
            "targetClientIds": target_ids,
            "params": {
                "conversationId": self.thread_id,
                "hostId": "local",
                "following": following
            }
        }));
        self.write_packet(&packet)
    }

    fn report(&self, state: Runtime) -> Result<(), DeliveryError> {
        if self
            .observed
            .borrow()
            .as_ref()
            .is_some_and(|obs| obs.status == state.status && obs.mode == state.mode && obs.approval == state.approval)
        {
            return Ok(());
        }
        self.observed.replace(Some(state.clone()));
        let cb = self.on_state.borrow().clone();
        if let Some(cb) = cb {
            cb(state).map_err(DeliveryError::Failed)?;
        }
        Ok(())
    }
}

/// Connection to the Codex Desktop IPC socket/pipe.
#[derive(Clone)]
pub struct DesktopConnection(Rc<Inner>);

impl DesktopConnection {
    /// Validates the socket path and prepares a new connection (connect occurs in `connect_host` / `connect`).
    pub fn new(
        path: &str,
        thread_id: &str,
        on_disconnect: Option<Rc<dyn Fn()>>,
        timeout_ms: Option<u64>,
    ) -> io::Result<Self> {
        if !Platform::CURRENT.is_windows() {
            check_socket(path)?;
        } else if path != CODEX_PIPE {
            return Err(io::Error::other("Invalid socket path"));
        }
        Ok(Self(Rc::new(Inner {
            path: path.to_owned(),
            thread_id: thread_id.to_owned(),
            timeout_ms: timeout_ms.unwrap_or(DEFAULT_DESKTOP_TIMEOUT_MS),
            on_disconnect,
            disconnect_fired: Cell::new(false),
            client_id: RefCell::new("initializing-client".into()),
            owner_id: RefCell::new(None),
            pending: RefCell::new(HashMap::new()),
            snapshot_result: RefCell::new(None),
            orphaned_snapshots: RefCell::new(Vec::new()),
            on_state: RefCell::new(None),
            observed: RefCell::new(None),
            refreshing: Cell::new(false),
            dirty: Cell::new(false),
            destroyed: Cell::new(false),
            write_ended: Cell::new(false),
            writer: RefCell::new(None),
            write_queue: RefCell::new(VecDeque::new()),
            write_notify: Rc::new(Notify::new()),
            read_abort: RefCell::new(None),
            write_abort: RefCell::new(None),
        })))
    }

    /// Connects to the Desktop IPC socket and performs `initialize`.
    pub async fn connect_host(&self) -> Result<(), DeliveryError> {
        if self.0.destroyed.get() {
            return Err(DeliveryError::Failed(io::Error::other("Desktop probe timed out")));
        }
        let connect_ms = self.0.timeout_ms.min(5_000);
        let deadline = Instant::now() + Duration::from_millis(connect_ms);
        let stream: ClientConnection = match sockets::connect(&self.0.path, deadline).await {
            Ok(s) => s,
            Err(err) if err.kind() == io::ErrorKind::TimedOut => return Err(DeliveryError::Failed(aborted_error())),
            Err(err) => return Err(DeliveryError::Failed(err)),
        };
        if self.0.destroyed.get() {
            return Err(DeliveryError::Failed(io::Error::other("Desktop probe timed out")));
        }
        self.attach_stream(stream);
        let initialized = self.request("initialize", Lossless::from(json!({ "clientType": "asb-bridge" })), 0).await?;
        static CLIENT_ID: LazyLock<Schema> =
            LazyLock::new(|| Schema::Object(vec![("clientId", Field::Needed(Schema::Text(vec![TextRule::Min(1)])))]));
        let parsed = CLIENT_ID.parse(initialized.get("result")).map_err(io::Error::from)?;
        let id = text_of(&parsed, "clientId").unwrap_or_default();
        self.0.client_id.replace(id);
        Ok(())
    }

    /// Connects to the Desktop IPC host and discovers the thread owner.
    pub async fn connect(&self) -> Result<(), DeliveryError> {
        self.connect_host().await?;
        let owner = self
            .request(
                "thread-owner-discovery",
                Lossless::from(json!({ "hostId": "local", "conversationId": self.0.thread_id })),
                1,
            )
            .await?;
        static SUPPORTS: LazyLock<Schema> =
            LazyLock::new(|| Schema::Object(vec![("supportsUntrustedAppInput", Field::Needed(zod::literal(true)))]));
        static OWNER_ID: LazyLock<Schema> = LazyLock::new(|| Schema::Text(vec![TextRule::Min(1)]));
        let _ = SUPPORTS.parse(owner.get("result")).map_err(io::Error::from)?;
        let handled = OWNER_ID.parse(owner.get("handledByClientId")).map_err(io::Error::from)?;
        let Lossless::String(owner_units) = handled else { unreachable!("string schema") };
        self.0.owner_id.replace(Some(owner_units.to_string_lossy()));
        Ok(())
    }

    fn attach_stream(&self, stream: ClientConnection) {
        let (reader, writer) = io_split::split_conn(stream);
        self.0.writer.replace(Some(writer));

        let inner_w = Rc::clone(&self.0);
        let w_handle = spawn_local(write_loop(inner_w)).abort_handle();
        self.0.write_abort.replace(Some(w_handle));

        let conn_r = self.clone();
        let r_handle = spawn_local(read_loop(conn_r, reader)).abort_handle();
        self.0.read_abort.replace(Some(r_handle));
    }

    async fn request(&self, method: &str, params: Lossless, version: u32) -> Result<Lossless, DeliveryError> {
        let id = random_uuid();
        let (tx, rx) = oneshot::channel();
        self.0.pending.borrow_mut().insert(id.clone(), tx);

        let mut map = IndexMap::new();
        map.insert("type".into(), Units::from("request").into());
        map.insert("requestId".into(), Units::from(id.as_str()).into());
        map.insert("sourceClientId".into(), Units::from(self.0.client_id.borrow().as_str()).into());
        if let Some(owner) = self.0.owner_id.borrow().as_ref() {
            map.insert("targetClientId".into(), Units::from(owner.as_str()).into());
        }
        map.insert("method".into(), Units::from(method).into());
        map.insert("params".into(), params);
        map.insert("version".into(), Lossless::Number(f64::from(version)));
        map.insert("timeoutMs".into(), Lossless::Number(self.0.timeout_ms.min(12_000) as f64));
        let packet = Lossless::Object(map);

        if let Err(err) = self.0.write_packet(&packet) {
            self.0.pending.borrow_mut().remove(&id);
            return Err(err);
        }

        let res = match timeout(Duration::from_millis(self.0.timeout_ms), rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => {
                Err(DeliveryError::Failed(io::Error::other("Desktop IPC disconnected; delivery may be unknown")))
            }
            Err(_) => {
                Err(DeliveryError::Failed(io::Error::other("Desktop request timed out; delivery may be unknown")))
            }
        };
        self.0.pending.borrow_mut().remove(&id);
        res
    }

    fn start_snapshot(&self) -> Result<oneshot::Receiver<Result<Lossless, DeliveryError>>, DeliveryError> {
        let (tx, rx) = oneshot::channel();
        if let Some(Some(previous)) = self.0.snapshot_result.borrow_mut().replace(Some(tx)) {
            // Keep overwritten sender alive so the earlier waiter ends only by its timer.
            self.0.orphaned_snapshots.borrow_mut().push(previous);
        }
        if let Err(err) = self.0.follow(true) {
            self.0.snapshot_result.borrow_mut().take();
            return Err(err);
        }
        Ok(rx)
    }

    async fn finish_snapshot(
        &self,
        rx: oneshot::Receiver<Result<Lossless, DeliveryError>>,
    ) -> Result<Lossless, DeliveryError> {
        let snap_ms = self.0.timeout_ms.min(10_000);
        let res = match timeout(Duration::from_millis(snap_ms), rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => {
                Err(DeliveryError::Failed(io::Error::other("Desktop IPC disconnected; delivery may be unknown")))
            }
            Err(_) => Err(DeliveryError::Failed(io::Error::other("Desktop snapshot timed out"))),
        };
        if let Some(Some(leftover)) = self.0.snapshot_result.borrow_mut().take() {
            self.0.orphaned_snapshots.borrow_mut().push(leftover);
        }
        self.0.orphaned_snapshots.borrow_mut().retain(|tx| !tx.is_closed());
        res
    }

    async fn snapshot(&self) -> Result<Lossless, DeliveryError> {
        let rx = self.start_snapshot()?;
        self.finish_snapshot(rx).await
    }

    fn runtime_from_snapshot(state: &Lossless) -> Runtime {
        let raw_status = state.get("threadRuntimeStatus");
        let status_type = raw_status.and_then(|s| text_of(s, "type"));
        let status = match status_type.as_deref() {
            Some("idle") => "idle",
            Some("active") => "busy",
            _ => "unknown",
        };
        let mode = permission_mode(state.get("currentPermissions"));
        let approval = raw_status.is_some_and(waiting_on_approval);
        Runtime::with_approval(status, mode, approval)
    }

    /// Subscribes to runtime state changes and delivers the initial snapshot state.
    pub async fn observe(&self, on_state: StateCallback) -> Result<(), DeliveryError> {
        self.0.on_state.replace(Some(on_state));
        self.refresh().await
    }

    /// Reads the live runtime status, permission mode, and approval wait flag from a snapshot.
    pub async fn runtime(&self) -> Result<Runtime, DeliveryError> {
        let state = self.snapshot().await?;
        Ok(Self::runtime_from_snapshot(&state))
    }

    /// Reads committed user/peer inputs from a snapshot.
    pub async fn inputs(&self) -> Result<Inputs, DeliveryError> {
        let state = self.snapshot().await?;
        Ok(desktop_inputs(state.get("turns"), state.get("turnHistory")))
    }

    /// Reads the thread working directory from a snapshot.
    pub async fn cwd(&self) -> Result<String, DeliveryError> {
        let state = self.snapshot().await?;
        Ok(text_of(&state, "cwd").unwrap_or_default())
    }

    async fn refresh(&self) -> Result<(), DeliveryError> {
        self.0.dirty.set(true);
        if self.0.refreshing.get() {
            return Ok(());
        }
        self.0.refreshing.set(true);
        let result = async {
            while self.0.dirty.get() && !self.0.destroyed.get() {
                self.0.dirty.set(false);
                let rt = self.runtime().await?;
                self.0.report(rt)?;
            }
            Ok(())
        }
        .await;
        self.0.refreshing.set(false);
        result
    }

    /// Synchronously starts the first snapshot request (`following: true`) before returning,
    /// then spawns only the async continuation so a snapshot in the same read chunk is matched.
    fn start_refresh(&self) -> Result<(), DeliveryError> {
        self.0.dirty.set(true);
        if self.0.refreshing.get() || self.0.destroyed.get() {
            return Ok(());
        }
        self.0.refreshing.set(true);
        self.0.dirty.set(false);
        let first_rx = match self.start_snapshot() {
            Ok(rx) => rx,
            Err(err) => {
                self.0.refreshing.set(false);
                return Err(err);
            }
        };
        let conn = self.clone();
        spawn_local(async move {
            let result: Result<(), DeliveryError> = async {
                let first_state = conn.finish_snapshot(first_rx).await?;
                conn.0.report(Self::runtime_from_snapshot(&first_state))?;
                while conn.0.dirty.get() && !conn.0.destroyed.get() {
                    conn.0.dirty.set(false);
                    let rt = conn.runtime().await?;
                    conn.0.report(rt)?;
                }
                Ok(())
            }
            .await;
            conn.0.refreshing.set(false);
            if let Err(err) = result {
                conn.0.destroy(Some(err));
            }
        });
        Ok(())
    }

    /// Submits one user/peer message, retrying once as a new turn if steering fails because the active turn ended.
    pub async fn submit(&self, text: &str, message_id: &str) -> Result<Delivered, DeliveryError> {
        let retry_msg = format!("Cannot steer conversation {} because its active turn already ended", self.0.thread_id);
        for attempt in 0.. {
            match self.submit_once(text, message_id).await {
                Ok(delivered) => return Ok(delivered),
                Err(DeliveryError::Refused(ref r)) if attempt == 0 && r.0 == retry_msg => continue,
                Err(err) => return Err(err),
            }
        }
        unreachable!("submit loop returns on ok or non-retryable error")
    }

    async fn submit_once(&self, text: &str, message_id: &str) -> Result<Delivered, DeliveryError> {
        let state = self.snapshot().await?;
        let status_type = state.get("threadRuntimeStatus").and_then(|s| text_of(s, "type"));
        let cwd = text_of(&state, "cwd").unwrap_or_default();
        let conversation_id = &self.0.thread_id;
        let input = json!([{ "type": "text", "text": text, "text_elements": [] }]);

        let (status, response) = match status_type.as_deref() {
            Some("idle") => {
                let params = Lossless::from(json!({
                    "conversationId": conversation_id,
                    "turnStart": {
                        "request": { "threadId": conversation_id, "clientUserMessageId": message_id, "input": input },
                        "context": { "responseItems": [], "inheritThreadSettings": true }
                    }
                }));
                ("started", self.request("thread-follower-start-turn", params, 2).await?)
            }
            Some("active") => {
                let params = Lossless::from(json!({
                    "conversationId": conversation_id,
                    "clientUserMessageId": message_id,
                    "input": input,
                    "restoreMessage": {
                        "id": message_id,
                        "text": text,
                        "cwd": cwd,
                        "createdAt": js::now_ms(),
                        "context": {
                            "prompt": text,
                            "addedFiles": [],
                            "fileAttachments": [],
                            "ideContext": null,
                            "imageAttachments": [],
                            "workspaceRoots": [cwd],
                            "commentAttachments": []
                        },
                        "responsesapiClientMetadata": {}
                    }
                }));
                ("steered", self.request("thread-follower-steer-turn", params, 1).await?)
            }
            _ => return Err(DeliveryRefused("Codex task is neither active nor idle".into()).into()),
        };

        let accepted = accepted_schema().parse(response.get("result")).map_err(io::Error::from)?;
        let inner = accepted.get("result").unwrap();
        let turn_id = text_of(inner, "turnId").or_else(|| inner.get("turn").and_then(|t| text_of(t, "id")));
        Ok(Delivered { status: status.into(), turn_id })
    }

    fn handle_frame(&self, body: &[u8]) -> Result<(), DeliveryError> {
        let text = String::from_utf8_lossy(body);
        let raw = parse_json(&text)?;
        let packet = packet_schema().parse(Some(&raw)).map_err(io::Error::from)?;
        let packet_type = text_of(&packet, "type").unwrap_or_default();

        if packet_type == "client-discovery-request"
            && let Some(req_id) = text_of(&packet, "requestId").filter(|s| !s.is_empty())
        {
            let reply = Lossless::from(json!({
                "type": "client-discovery-response",
                "requestId": req_id,
                "response": { "canHandle": false }
            }));
            self.0.write_packet(&reply)?;
            return Ok(());
        }

        if packet_type == "response"
            && let Some(req_id) = text_of(&packet, "requestId").filter(|s| !s.is_empty())
        {
            if let Some(tx) = self.0.pending.borrow_mut().remove(&req_id) {
                match text_of(&packet, "resultType").as_deref() {
                    Some("success") => {
                        let _ = tx.send(Ok(packet));
                    }
                    Some("error") => {
                        let msg = text_of(&packet, "error").unwrap_or_else(|| "Desktop request rejected".into());
                        let _ = tx.send(Err(DeliveryRefused(msg).into()));
                    }
                    _ => {
                        let _ = tx
                            .send(Err(DeliveryError::Failed(io::Error::other("Invalid Desktop response result type"))));
                    }
                }
            }
            return Ok(());
        }

        if packet_type == "broadcast"
            && text_of(&packet, "method").as_deref() == Some("thread-stream-state-changed")
            && text_of(&packet, "sourceClientId") == *self.0.owner_id.borrow()
        {
            let params = stream_params_schema().parse(packet.get("params")).map_err(io::Error::from)?;
            // Thread check runs before stream version check: another thread with version != 11 is ignored.
            if text_of(&params, "conversationId").as_deref() != Some(self.0.thread_id.as_str()) {
                return Ok(());
            }
            if packet.get("version") != Some(&Lossless::Number(11.0)) {
                return Err(DeliveryError::Failed(io::Error::other("Unsupported Desktop stream version")));
            }
            let change = params.get("change").unwrap();
            let change_type = text_of(change, "type").unwrap_or_default();
            if change_type == "snapshot" {
                // Keep outer slot filled until `snapshot()` clears it, so a second bad snapshot in the same chunk still fails.
                if self.0.snapshot_result.borrow().is_some() {
                    let parsed = snapshot_schema().parse(change.get("conversationState")).map_err(io::Error::from)?;
                    if let Some(tx) = self.0.snapshot_result.borrow_mut().as_mut().and_then(Option::take) {
                        let _ = tx.send(Ok(parsed));
                    }
                }
            } else if self.0.on_state.borrow().is_some() && change_type == "patches" {
                let patches = list_of(change, "patches");
                let relevant = patches.iter().any(|patch| {
                    let path = list_of(patch, "path");
                    path.is_empty()
                        || matches!(
                            path[0].as_path_key().as_deref(),
                            Some("threadRuntimeStatus" | "currentPermissions")
                        )
                });
                if relevant {
                    let observed = self.0.observed.borrow().clone();
                    if let Some(mut state) = observed {
                        static STATUS_ONLY: LazyLock<Schema> = LazyLock::new(status_schema);
                        static PERMS_ONLY: LazyLock<Schema> = LazyLock::new(current_permissions_schema);
                        for patch in patches {
                            let path = list_of(patch, "path");
                            if path.is_empty() {
                                state.status = "unknown".into();
                                state.mode = "unknown".into();
                            } else {
                                let head = path[0].as_path_key();
                                if head.as_deref() == Some("threadRuntimeStatus") && path.len() == 1 {
                                    let val = patch.get("value").and_then(|v| STATUS_ONLY.fit(v));
                                    state.status = match val.as_ref().and_then(|v| text_of(v, "type")).as_deref() {
                                        Some("idle") => "idle".into(),
                                        Some("active") => "busy".into(),
                                        _ => "unknown".into(),
                                    };
                                    state.approval = Some(val.as_ref().is_some_and(waiting_on_approval));
                                } else if head.as_deref() == Some("threadRuntimeStatus") {
                                    state.status = "unknown".into();
                                } else if head.as_deref() == Some("currentPermissions") && path.len() == 1 {
                                    let val = patch.get("value").and_then(|v| PERMS_ONLY.fit(v));
                                    state.mode = permission_mode(val.as_ref()).into();
                                } else if head.as_deref() == Some("currentPermissions") {
                                    state.mode = "unknown".into();
                                }
                            }
                        }
                        self.0.report(state)?;
                    }
                    self.start_refresh()?;
                }
            }
        }
        Ok(())
    }

    /// Closes the connection. `immediate = true` destroys immediately with `"Desktop probe timed out"`.
    /// `immediate = false` sends `following: false` (when owned), ends writes cleanly, and hard-closes after 250 ms.
    pub fn close(&self, immediate: bool) {
        if immediate {
            self.0.destroy(Some(DeliveryError::Failed(io::Error::other("Desktop probe timed out"))));
            return;
        }
        if !self.0.destroyed.get() && !self.0.write_ended.get() {
            if self.0.owner_id.borrow().is_some() {
                let _ = self.0.follow(false);
            }
            if !self.0.destroyed.get() && !self.0.write_ended.replace(true) {
                self.0.write_queue.borrow_mut().push_back(OutMsg::End);
                self.0.write_notify.notify_one();
                let weak = Rc::downgrade(&self.0);
                spawn_local(async move {
                    sleep(Duration::from_millis(250)).await;
                    if let Some(inner) = weak.upgrade() {
                        inner.destroy(None);
                    }
                });
            }
        }
    }
}

trait PathKeyExt {
    fn as_path_key(&self) -> Option<String>;
}

impl PathKeyExt for Lossless {
    fn as_path_key(&self) -> Option<String> {
        match self {
            Lossless::String(u) => Some(u.to_string_lossy()),
            Lossless::Number(_) => Some(js::stringify_lossless(self)),
            _ => None,
        }
    }
}

async fn write_loop(inner: Rc<Inner>) {
    let notify = Rc::clone(&inner.write_notify);
    loop {
        let front_kind = match inner.write_queue.borrow().front() {
            None => None,
            Some(OutMsg::End) => Some(true),
            Some(OutMsg::Bytes(_, _)) => Some(false),
        };
        let Some(is_end) = front_kind else {
            notify.notified().await;
            continue;
        };
        if is_end {
            let writer = inner.writer.borrow_mut().take();
            if let Some(mut w) = writer {
                io_split::shutdown_end(&mut w).await;
            }
            let _ = inner.write_queue.borrow_mut().pop_front();
            return;
        }
        // Keep the front frame in `write_queue` until every byte is written so concurrent
        // `write_packet` and `close` calls queue behind it instead of seeing an empty queue with no writer.
        loop {
            let step = {
                let queue = inner.write_queue.borrow();
                let Some(OutMsg::Bytes(bytes, offset)) = queue.front() else {
                    break;
                };
                if *offset >= bytes.len() {
                    drop(queue);
                    let _ = inner.write_queue.borrow_mut().pop_front();
                    break;
                }
                let guard = inner.writer.borrow();
                let Some(w) = guard.as_ref() else { return };
                io_split::try_write_end(w, &bytes[*offset..])
            };
            match step {
                Ok(0) => {
                    inner
                        .destroy(Some(DeliveryError::Failed(io::Error::new(io::ErrorKind::BrokenPipe, "write EPIPE"))));
                    return;
                }
                Ok(n) => {
                    let done = {
                        let mut queue = inner.write_queue.borrow_mut();
                        match queue.front_mut() {
                            Some(OutMsg::Bytes(bytes, offset)) => {
                                *offset += n;
                                *offset >= bytes.len()
                            }
                            _ => false,
                        }
                    };
                    if done {
                        let _ = inner.write_queue.borrow_mut().pop_front();
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    let Some(w) = inner.writer.borrow_mut().take() else { return };
                    let wait_res = io_split::writable_end(&w).await;
                    if inner.destroyed.get() {
                        return;
                    }
                    inner.writer.replace(Some(w));
                    if let Err(err) = wait_res {
                        inner.destroy(Some(DeliveryError::Failed(call_error("write", &err))));
                        return;
                    }
                }
                Err(err) => {
                    inner.destroy(Some(DeliveryError::Failed(call_error("write", &err))));
                    return;
                }
            }
        }
    }
}

async fn read_loop(conn: DesktopConnection, mut reader: io_split::ReadEnd) {
    let mut header = [0u8; 4];
    let mut header_bytes = 0usize;
    let mut frame_length = 0usize;
    let mut frame_buf = Vec::<u8>::new();
    let mut chunk = vec![0u8; DESKTOP_READ_BYTES];

    loop {
        let n = match io_split::read_end(&mut reader, &mut chunk).await {
            Ok(0) => {
                conn.0.destroy(None);
                return;
            }
            Ok(n) => n,
            Err(err) => {
                conn.0.destroy(Some(DeliveryError::Failed(call_error("read", &err))));
                return;
            }
        };
        let mut offset = 0usize;
        let step: Result<(), DeliveryError> = (|| {
            while offset < n {
                if frame_length == 0 {
                    let take = (4 - header_bytes).min(n - offset);
                    header[header_bytes..header_bytes + take].copy_from_slice(&chunk[offset..offset + take]);
                    header_bytes += take;
                    offset += take;
                    if header_bytes < 4 {
                        return Ok(());
                    }
                    let len = u32::from_le_bytes(header) as usize;
                    header_bytes = 0;
                    if len == 0 || len > MAX_DESKTOP_FRAME_BYTES {
                        return Err(DeliveryError::Failed(io::Error::other(format!(
                            "Invalid Desktop IPC frame size: {len} bytes (limit {MAX_DESKTOP_FRAME_BYTES})"
                        ))));
                    }
                    frame_length = len;
                    frame_buf.clear();
                    frame_buf.reserve(len.min(1024 * 1024));
                }
                let take = (frame_length - frame_buf.len()).min(n - offset);
                if take > 0 {
                    frame_buf.extend_from_slice(&chunk[offset..offset + take]);
                    offset += take;
                }
                if frame_buf.len() < frame_length {
                    return Ok(());
                }
                let body = std::mem::take(&mut frame_buf);
                frame_length = 0;
                conn.handle_frame(&body)?;
            }
            Ok(())
        })();
        if let Err(err) = step {
            // An error in one frame drops the rest of the chunk and destroys the connection.
            conn.0.destroy(Some(err));
            return;
        }
        // Let the caller resume on any resolved request/snapshot before reading the next chunk or EOF.
        tokio::task::yield_now().await;
    }
}

/// Watches a Codex Desktop thread for runtime status and permission changes.
pub async fn watch_desktop(
    path: &str,
    thread_id: &str,
    on_state: StateCallback,
    on_disconnect: Rc<dyn Fn()>,
) -> Result<Rc<dyn Fn()>, DeliveryError> {
    let conn = DesktopConnection::new(path, thread_id, Some(on_disconnect), None)?;
    if let Err(err) = async {
        conn.connect().await?;
        conn.observe(on_state).await
    }
    .await
    {
        conn.close(false);
        return Err(err);
    }
    Ok(Rc::new(move || conn.close(false)))
}

/// Delivers one message to a Codex Desktop thread.
pub async fn deliver_to_desktop(
    path: &str,
    thread_id: &str,
    message_id: &str,
    text: &str,
) -> Result<Delivered, DeliveryError> {
    let _ = zod::uuid().parse(Some(&Units::from(thread_id).into())).map_err(io::Error::from)?;
    let _ = zod::uuid().parse(Some(&Units::from(message_id).into())).map_err(io::Error::from)?;
    let conn = DesktopConnection::new(path, thread_id, None, None)?;
    let result = async {
        conn.connect().await?;
        conn.submit(text, message_id).await
    }
    .await;
    conn.close(false);
    result
}

/// Reads the live runtime state of a Codex Desktop thread.
pub async fn read_desktop_runtime(path: &str, thread_id: &str) -> Result<Runtime, DeliveryError> {
    let conn = DesktopConnection::new(path, thread_id, None, None)?;
    let result = async {
        conn.connect().await?;
        conn.runtime().await
    }
    .await;
    conn.close(false);
    result
}

/// Reads the working directory of a Codex Desktop thread, with optional overall probe deadline.
pub async fn read_desktop_cwd(path: &str, thread_id: &str, timeout_ms: Option<u64>) -> Result<String, DeliveryError> {
    let conn = DesktopConnection::new(path, thread_id, None, timeout_ms)?;
    let work = async {
        conn.connect().await?;
        conn.cwd().await
    };
    let result = match timeout_ms {
        Some(ms) => {
            let deadline = Instant::now() + Duration::from_millis(ms);
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => {
                    conn.close(true);
                    Err(DeliveryError::Failed(io::Error::other("Desktop probe timed out")))
                }
                res = work => res,
            }
        }
        None => work.await,
    };
    conn.close(timeout_ms.is_some());
    result
}

/// Reads committed inputs of a Codex Desktop thread.
pub async fn read_desktop_inputs(
    path: &str,
    thread_id: &str,
    timeout_ms: Option<u64>,
) -> Result<Inputs, DeliveryError> {
    let conn = DesktopConnection::new(path, thread_id, None, timeout_ms)?;
    let result = async {
        conn.connect().await?;
        conn.inputs().await
    }
    .await;
    conn.close(false);
    result
}
