//! Core ASB Bridge state machine: receiver lifecycle, database access, exclusive queue,
//! status, and shutdown. Send, receive, and idle/policy logic live in sibling modules.

mod db;
mod idle;
mod receive;
mod send;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::io;
use std::rc::{Rc, Weak};
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::platform::{Env, Platform, current_env};
use asb_core::process::{random_hex, random_uuid};
use asb_core::program::log_error;
use indexmap::IndexMap;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension as _, Params, params};
use tokio::sync::oneshot;
use tokio::task::{AbortHandle, spawn_local};

use db::{
    CLEAR_WAITS, begin_session_in_db, cell_i64, cell_opt_i64, cell_opt_text, cell_text, deferred_transaction,
    open_database, query_messages, query_subscriptions, read_held, read_own_hop, read_receiver, read_runtime,
    sqlite_err, unread_count,
};
pub use db::{MessageRow, ReceiverRow, SessionInfo, SubscriptionRow};

use crate::host::{Host, Runtime, StoredRuntime, Target};
use crate::outbound::{ExactReceipt, OutboundHandlers, OutboundServer, outbound_server};
use crate::peer::{
    Frame, FrameKind, Inbox, Peer, RegisterIdentity, Registration, SendOptions, codex_name_base, find_peer_process,
    inbox, peer_address, peers, register, send_frames, socket_path,
};
use crate::platform::{check_pid_i64, outbox_path, process_start, process_start_i64};
use crate::zod::{self, Schema, pattern};

/// 12 hours in milliseconds.
pub const SUBSCRIPTION_LIFETIME_MS: i64 = 12 * 60 * 60 * 1000;

/// Inbound delivery policy of a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Default,
    Accept,
    Hold,
    Refuse,
}

impl Policy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Accept => "accept",
            Self::Hold => "hold",
            Self::Refuse => "refuse",
        }
    }

    pub fn parse(value: Option<&Lossless>) -> io::Result<Self> {
        static SCHEMA: LazyLock<Schema> = LazyLock::new(policy_schema);
        let parsed = SCHEMA.parse(value)?;
        let Lossless::String(text) = parsed else {
            return Err(io::Error::other("Invalid policy"));
        };
        match text.to_string_lossy().as_str() {
            "default" => Ok(Self::Default),
            "accept" => Ok(Self::Accept),
            "hold" => Ok(Self::Hold),
            "refuse" => Ok(Self::Refuse),
            _ => Err(io::Error::other("Invalid policy")),
        }
    }
}

/// `policySchema = z.enum(['default', 'accept', 'hold', 'refuse'])`.
pub fn policy_schema() -> Schema {
    zod::one_of(&["default", "accept", "hold", "refuse"])
}

/// Return value of `Bridge::send_message` and `Bridge::send_reference`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendResult {
    pub message_id: Option<String>,
    pub subscription_id: Option<String>,
    pub status: Option<String>,
}

impl SendResult {
    /// Serializes with exact baseline key order: `messageId`, `subscriptionId`, `status`.
    pub fn to_lossless(&self) -> Lossless {
        object([
            ("messageId", opt_str(self.message_id.as_deref())),
            ("subscriptionId", opt_str(self.subscription_id.as_deref())),
            ("status", opt_str(self.status.as_deref())),
        ])
    }
}

/// Open approval and question wait counts and timestamps stored by `Bridge::set_waits`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waits {
    pub approvals: i64,
    pub questions: i64,
    pub approval_at: Option<i64>,
    pub question_at: Option<i64>,
}

/// Pattern matching a single `<cross-session-message ...>\n...\n</cross-session-message>` envelope.
pub(crate) static ENVELOPE_BODY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?s)^<cross-session-message[\s\u{feff}--\u{85}][^>]*>\n(.*)\n</cross-session-message>$")
});

/// Extracts the bare body of a stored message (without its cross-session envelope unless phone_input).
pub fn message_body(message: &MessageRow) -> &str {
    if message.phone_input != 0 {
        return &message.text;
    }
    ENVELOPE_BODY.captures(&message.text).and_then(|c| c.get(1)).map_or(message.text.as_str(), |m| m.as_str())
}

pub(crate) fn object(entries: impl IntoIterator<Item = (&'static str, Lossless)>) -> Lossless {
    Lossless::Object(entries.into_iter().map(|(k, v)| (Units::from(k), v)).collect())
}

pub(super) fn opt_str(value: Option<&str>) -> Lossless {
    value.map_or(Lossless::Null, |s| Units::from(s).into())
}

/// Decrements `incoming_messages` unconditionally when an incoming frame handler finishes.
struct IncomingCountGuard(Rc<BridgeInner>);
impl Drop for IncomingCountGuard {
    fn drop(&mut self) {
        let count = self.0.incoming_messages.get();
        if count > 0 {
            self.0.incoming_messages.set(count - 1);
        }
    }
}

/// Signals the next queued task in `exclusive` unconditionally on drop.
struct SerialGate(Option<oneshot::Sender<()>>);
impl Drop for SerialGate {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

pub(super) struct BridgeInner {
    pub(super) thread_id: String,
    pub(super) config_dir: String,
    pub(super) ipc_path: String,
    pub(super) env: Option<Env>,
    pub(super) host: Rc<dyn Host>,
    pub(super) db: RefCell<Option<Connection>>,
    pub(super) listener: RefCell<Option<Inbox>>,
    pub(super) outbound: RefCell<Option<OutboundServer>>,
    pub(super) registration: RefCell<Option<Registration>>,
    pub(super) closing: Cell<bool>,
    pub(super) owns_receiver: Cell<bool>,
    pub(super) proc_start: RefCell<Option<String>>,
    pub(super) serial_tail: RefCell<Option<oneshot::Receiver<()>>>,
    pub(super) expiry_timer: RefCell<Option<AbortHandle>>,
    pub(super) incoming_messages: Cell<usize>,
}

/// Cloneable handle to one Bridge instance for a session/thread.
#[derive(Clone)]
pub struct Bridge(pub(super) Rc<BridgeInner>);

impl Bridge {
    /// Opens or creates the state database for `thread_id` and binds `host`.
    pub fn new(
        thread_id: &str,
        config_dir: &str,
        state_dir: &str,
        ipc_path: &str,
        host: Rc<dyn Host>,
    ) -> io::Result<Self> {
        Self::open_with_host(thread_id, config_dir, state_dir, ipc_path, None, |_| host)
    }

    /// Same as `new`, with an explicit environment map (for deterministic engine discovery in tests).
    pub fn with_env(
        thread_id: &str,
        config_dir: &str,
        state_dir: &str,
        ipc_path: &str,
        host: Rc<dyn Host>,
        env: Env,
    ) -> io::Result<Self> {
        Self::open_with_host(thread_id, config_dir, state_dir, ipc_path, Some(env), |_| host)
    }

    /// Opens a Bridge with the default Codex host (`codexHost` of `bridge.ts`), reading `self.target()` on each call.
    pub fn open_codex(
        thread_id: &str,
        config_dir: &str,
        state_dir: &str,
        ipc_path: &str,
        env: Option<Env>,
        request_timeout_ms: Option<u64>,
    ) -> io::Result<Self> {
        let tid = thread_id.to_owned();
        Self::open_with_host(thread_id, config_dir, state_dir, ipc_path, env, move |weak| {
            crate::codex::CodexHost::new(
                tid,
                Rc::new(move || {
                    let inner = weak.upgrade().ok_or_else(|| io::Error::other("Cannot use a closed database"))?;
                    Bridge(inner).target()
                }),
                request_timeout_ms,
            )
        })
    }

    fn open_with_host(
        thread_id: &str,
        config_dir: &str,
        state_dir: &str,
        ipc_path: &str,
        env: Option<Env>,
        make_host: impl FnOnce(std::rc::Weak<BridgeInner>) -> Rc<dyn Host>,
    ) -> io::Result<Self> {
        let _ = zod::uuid().parse(Some(&Units::from(thread_id).into()))?;
        let db = open_database(state_dir, thread_id)?;
        let rc = Rc::new_cyclic(|weak| BridgeInner {
            thread_id: thread_id.to_owned(),
            config_dir: config_dir.to_owned(),
            ipc_path: ipc_path.to_owned(),
            env,
            host: make_host(weak.clone()),
            db: RefCell::new(Some(db)),
            listener: RefCell::new(None),
            outbound: RefCell::new(None),
            registration: RefCell::new(None),
            closing: Cell::new(false),
            owns_receiver: Cell::new(false),
            proc_start: RefCell::new(None),
            serial_tail: RefCell::new(None),
            expiry_timer: RefCell::new(None),
            incoming_messages: Cell::new(0),
        });
        Ok(Self(rc))
    }

    pub fn thread_id(&self) -> &str {
        &self.0.thread_id
    }

    pub fn config_dir(&self) -> &str {
        &self.0.config_dir
    }

    pub fn ipc_path(&self) -> &str {
        &self.0.ipc_path
    }

    pub(super) fn active_env(&self) -> Env {
        self.0.env.clone().unwrap_or_else(current_env)
    }

    pub(super) fn uses_agy_queue(&self) -> io::Result<bool> {
        Ok(matches!(self.0.host.transport()?.as_str(), "agy" | "mcode"))
    }

    /// Runs `work` synchronously with the open database connection. Never held across `.await`.
    pub fn with_db<T>(&self, work: impl FnOnce(&Connection) -> io::Result<T>) -> io::Result<T> {
        let guard = self.0.db.borrow();
        let db = guard.as_ref().ok_or_else(|| io::Error::other("Cannot use a closed database"))?;
        work(db)
    }

    /// Executes one SQL statement and returns the number of changed rows.
    pub(super) fn run(&self, sql: &str, params: impl Params) -> io::Result<usize> {
        self.with_db(|db| db.execute(sql, params).map_err(sqlite_err))
    }

    /// Runs `operation` strictly after all previously queued exclusive operations in FIFO order.
    /// The operation runs inside its own `spawn_local` task so dropping the returned future never
    /// cancels an in-flight write or state transition.
    pub fn exclusive<T: 'static, F: Future<Output = T> + 'static>(
        &self,
        operation: F,
    ) -> impl Future<Output = T> + use<T, F> {
        let prev = self.0.serial_tail.borrow_mut().take();
        let (next_tx, next_rx) = oneshot::channel::<()>();
        self.0.serial_tail.replace(Some(next_rx));
        let (result_tx, result_rx) = oneshot::channel::<T>();
        spawn_local(async move {
            let _gate = SerialGate(Some(next_tx));
            if let Some(prev) = prev {
                let _ = prev.await;
            }
            let output = operation.await;
            let _ = result_tx.send(output);
        });
        async move { result_rx.await.expect("exclusive task exited without sending") }
    }

    /// Starts a new lifecycle generation in an immediate transaction.
    /// With `expected`, does nothing and returns `Ok(None)` if the stored generation differs.
    pub fn begin_session(&self, expected: Option<&str>) -> io::Result<Option<String>> {
        self.with_db(|db| begin_session_in_db(db, expected))
    }

    /// Returns the stored lifecycle generation, active flag, and current receiver PID.
    pub fn session(&self) -> io::Result<Option<SessionInfo>> {
        self.with_db(|db| {
            db.query_row(
                "SELECT generation,active,(SELECT pid FROM receiver WHERE singleton=1) AS pid \
                 FROM lifecycle WHERE singleton=1",
                [],
                |row| {
                    Ok(SessionInfo {
                        generation: cell_text(row, 0),
                        active: cell_i64(row, 1),
                        pid: cell_opt_i64(row, 2),
                    })
                },
            )
            .optional()
            .map_err(sqlite_err)
        })
    }

    /// Stores the Codex transport target (`desktop` or `app-server`).
    pub fn set_target(&self, target: &Target) -> io::Result<()> {
        target.validate()?;
        self.run(
            "INSERT INTO transport VALUES (1,?,?) \
             ON CONFLICT(singleton) DO UPDATE SET kind=excluded.kind,path=excluded.path",
            params![target.kind, target.path],
        )?;
        Ok(())
    }

    /// Reads the stored transport target, defaulting to `desktop` at `ipc_path`.
    pub fn target(&self) -> io::Result<Target> {
        let row = self.with_db(|db| {
            db.query_row("SELECT kind,path FROM transport WHERE singleton=1", [], |row| {
                Ok(Target { kind: cell_text(row, 0), path: cell_text(row, 1) })
            })
            .optional()
            .map_err(sqlite_err)
        })?;
        let target = row.unwrap_or_else(|| Target::desktop(&self.0.ipc_path));
        target.validate()?;
        Ok(target)
    }

    /// Marks the session inactive, expires outgoing idle requests, and returns the receiver claim row.
    pub fn end_session(&self) -> io::Result<Option<ReceiverRow>> {
        self.with_db(|db| {
            deferred_transaction(db, || {
                db.execute(
                    "INSERT INTO lifecycle (singleton,generation,active,ended_at) VALUES (1,?,0,?) \
                     ON CONFLICT(singleton) DO UPDATE SET active=0, ended_at=excluded.ended_at",
                    params![random_uuid(), js::now_ms()],
                )
                .map_err(sqlite_err)?;
                db.execute(
                    "UPDATE idle_requests SET status='expired' WHERE direction='out' AND status IN ('waiting','unknown')",
                    [],
                )
                .map_err(sqlite_err)?;
                read_receiver(db)
            })
        })
    }

    /// Claims receiver ownership, opens the inbox and outbox sockets, writes the registry row,
    /// restores agy/mcode queued rows, and routes pending messages.
    pub async fn start(&self, directory: &str, cwd: &str, generation: Option<&str>) -> io::Result<()> {
        if let Some(generation_id) = generation {
            let _ = zod::uuid().parse(Some(&Units::from(generation_id).into()))?;
        }
        let bridge = self.clone();
        let directory = directory.to_owned();
        let cwd = cwd.to_owned();
        let generation = generation.map(str::to_owned);
        self.exclusive(async move { bridge.start_locked(&directory, &cwd, generation.as_deref()).await }).await
    }

    async fn start_locked(&self, directory: &str, cwd: &str, generation: Option<&str>) -> io::Result<()> {
        if self.0.closing.get() {
            return Err(io::Error::other("Receiver is closing"));
        }
        if self.0.listener.borrow().is_some() {
            return Ok(());
        }
        let old = self.with_db(read_receiver)?;
        if let Some(old) = &old {
            let alive = match check_pid_i64(old.pid) {
                Ok(()) => true,
                Err((code, _)) if code == "ESRCH" => false,
                Err((code, _)) if code == "EPERM" => true,
                Err((_, msg)) => return Err(io::Error::other(msg)),
            };
            if alive && process_start_i64(old.pid).await? == old.proc_start {
                return Err(io::Error::other("Receiver is already starting or running"));
            }
        }
        let host_pid = self.0.host.pid();
        let proc_start = process_start(host_pid).await?;
        self.with_db(|db| {
            deferred_transaction(db, || {
                if let Some(generation_id) = generation {
                    let active: Option<i64> = db
                        .query_row(
                            "SELECT 1 FROM lifecycle WHERE singleton=1 AND generation=? AND active=1",
                            [generation_id],
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(sqlite_err)?;
                    if active.is_none() {
                        return Err(io::Error::other("Session ended or was replaced before receiver startup"));
                    }
                }
                if let Some(old) = &old {
                    db.execute(
                        "DELETE FROM receiver WHERE singleton=1 AND pid=? AND proc_start=?",
                        params![old.pid, old.proc_start],
                    )
                    .map_err(sqlite_err)?;
                }
                let changes = db
                    .execute("INSERT OR IGNORE INTO receiver VALUES (1,?,?)", params![i64::from(host_pid), proc_start])
                    .map_err(sqlite_err)?;
                if changes == 0 {
                    return Err(io::Error::other("Another receiver claimed this task"));
                }
                if generation.is_none() {
                    let _ = begin_session_in_db(db, None)?;
                }
                Ok(())
            })
        })?;
        self.0.owns_receiver.set(true);
        self.0.proc_start.replace(Some(proc_start.clone()));
        self.run("UPDATE messages SET status='unknown',awaiting_input=0 WHERE status='submitting'", [])?;

        let token = Platform::CURRENT.is_windows().then(|| random_hex(16));
        let weak = Rc::downgrade(&self.0);
        let socket_name = format!("{host_pid}.sock");
        let listener = inbox(
            directory,
            move |frame| {
                let Some(inner) = weak.upgrade() else { return Ok(()) };
                if inner.closing.get() {
                    return Ok(());
                }
                let is_non_control = !frame.is_control();
                if is_non_control {
                    inner.incoming_messages.set(inner.incoming_messages.get() + 1);
                }
                let bridge = Bridge(inner);
                let task_bridge = bridge.clone();
                drop(bridge.exclusive(async move {
                    let _count_guard = is_non_control.then(|| IncomingCountGuard(Rc::clone(&task_bridge.0)));
                    let step = async {
                        task_bridge.receive(frame).await?;
                        drop(_count_guard);
                        task_bridge.flush_idle().await
                    };
                    if step.await.is_err() {
                        log_error("Peer message handling failed; inspect bridge status.");
                    }
                }));
                Ok(())
            },
            Some(&socket_name),
            token.as_deref(),
        )?;
        let address = listener.address.clone();
        self.0.listener.replace(Some(listener));
        let hop = random_hex(12);
        self.run("UPDATE runtime SET hop_token=? WHERE singleton=1", [&hop])?;
        if self.0.closing.get() {
            return Err(io::Error::other("Receiver is closing"));
        }
        let out_path = outbox_path(&socket_path(&address)?, Platform::CURRENT)?;
        let handlers = Rc::new(BridgeOutboxHandlers(Rc::downgrade(&self.0)));
        let server = outbound_server(&out_path, &self.0.config_dir, &address, token.as_deref(), handlers)?;
        self.0.outbound.replace(Some(server));
        let status = self.runtime()?.status;
        let name_base = self.0.host.name_base().or_else(|| {
            self.0.env.clone().map(|env| {
                let func: crate::peer::NameBase = Rc::new(move |cwd: &str, id: &str| codex_name_base(&env, cwd, id));
                func
            })
        });
        let identity = RegisterIdentity {
            pid: host_pid,
            proc_start: Some(proc_start),
            entrypoint: Some(self.0.host.entrypoint().into()),
            name_base,
            extra: self.0.host.extra_row(),
        };
        let reg = register(&self.0.config_dir, &self.0.thread_id, &address, cwd, &status, token, identity).await?;
        self.0.registration.replace(Some(reg));
        if self.0.closing.get() {
            return Err(io::Error::other("Receiver is closing"));
        }
        if self.uses_agy_queue()? {
            let restored = self.with_db(|db| {
                query_messages(
                    db,
                    "SELECT * FROM messages WHERE direction='in' AND status='accepted' \
                     AND (awaiting_input=1 OR kind<>'message') AND expires_at IS NOT NULL \
                     AND desktop_input_id IS NOT NULL ORDER BY created_at,id",
                )
            })?;
            for message in restored {
                if self.0.closing.get() {
                    break;
                }
                if let Some(input_id) = message.desktop_input_id.clone() {
                    let body = message_body(&message).to_owned();
                    self.deliver_to_host(&message, &input_id, &body).await?;
                }
            }
            if !self.0.closing.get() {
                let _ = self.sync_inputs().await?;
            }
        }
        let pending = self.with_db(|db| {
            query_messages(
                db,
                "SELECT * FROM messages WHERE direction='in' AND status='pending' ORDER BY created_at,rowid",
            )
        })?;
        for message in pending {
            if self.0.closing.get() {
                break;
            }
            self.route(&message).await?;
        }
        Ok(())
    }

    /// Updates runtime status and mode, refreshes registration synchronously, and if listening
    /// queues an input sync / idle flush on the exclusive queue.
    pub fn update_runtime(
        &self,
        state: &Runtime,
        renamed: bool,
    ) -> io::Result<Option<impl Future<Output = ()> + 'static>> {
        if self.0.closing.get() {
            return Ok(None);
        }
        let now = js::now_ms();
        self.with_db(|db| {
            deferred_transaction(db, || {
                db.execute(
                    "UPDATE runtime SET updated_at=CASE WHEN status<>? THEN ? ELSE updated_at END,status=?,mode=? \
                     WHERE singleton=1",
                    params![state.status, now, state.status, state.mode],
                )
                .map_err(sqlite_err)?;
                if state.status == "unknown" {
                    db.execute(&format!("UPDATE runtime SET {CLEAR_WAITS} WHERE singleton=1"), [])
                        .map_err(sqlite_err)?;
                } else if let Some(approval) = state.approval {
                    let waiting = i64::from(state.status == "busy" && approval);
                    db.execute(
                        "UPDATE runtime SET approvals=?,approval_at=CASE WHEN ?=1 THEN coalesce(approval_at,?) END \
                         WHERE singleton=1",
                        params![waiting, waiting, now],
                    )
                    .map_err(sqlite_err)?;
                }
                Ok(())
            })
        })?;
        if let Some(reg) = self.0.registration.borrow().as_ref() {
            reg.update(&state.status, renamed)?;
        }
        if self.0.listener.borrow().is_some() {
            let bridge = self.clone();
            let is_idle = state.status == "idle";
            let fut = self.exclusive(async move {
                let step = async {
                    if is_idle || bridge.uses_agy_queue()? {
                        let _ = bridge.sync_inputs().await?;
                    }
                    bridge.flush_idle().await
                };
                if step.await.is_err() {
                    log_error("Inbound state update failed.");
                }
            });
            return Ok(Some(fut));
        }
        Ok(None)
    }

    /// Stores open approval and question counts and times (used by OpenCode host).
    pub fn set_waits(&self, waits: Waits) -> io::Result<()> {
        if self.0.closing.get() {
            return Ok(());
        }
        let approval_at = if waits.approvals != 0 { waits.approval_at } else { None };
        let question_at = if waits.questions != 0 { waits.question_at } else { None };
        self.run(
            "UPDATE runtime SET approvals=?,questions=?,approval_at=?,question_at=? WHERE singleton=1",
            params![waits.approvals, waits.questions, approval_at, question_at],
        )?;
        Ok(())
    }

    /// Reads the stored runtime row (`status`, `mode`, `updated_at`).
    pub fn runtime(&self) -> io::Result<StoredRuntime> {
        self.with_db(read_runtime)
    }

    /// Reads the live runtime directly from the host.
    pub async fn host_runtime(&self) -> io::Result<Runtime> {
        self.0.host.runtime().await
    }

    pub(super) fn own_hop(&self) -> io::Result<Option<String>> {
        self.with_db(read_own_hop)
    }

    pub(super) fn unread_count(&self) -> io::Result<usize> {
        self.with_db(unread_count)
    }

    pub(super) fn receiver(&self) -> io::Result<Peer> {
        let matches: Vec<Peer> =
            peers(&self.0.config_dir)?.into_iter().filter(|peer| peer.session_id == self.0.thread_id).collect();
        if matches.len() != 1 || matches[0].entrypoint.as_deref() != Some(self.0.host.entrypoint()) {
            return Err(io::Error::other(self.0.host.receiver_error()));
        }
        Ok(matches.into_iter().next().expect("checked length 1"))
    }

    /// Full status object in exact baseline key order.
    pub fn status(&self) -> io::Result<Lossless> {
        let receiver = peers(&self.0.config_dir)?.into_iter().find(|peer| {
            peer.session_id == self.0.thread_id && peer.entrypoint.as_deref() == Some(self.0.host.entrypoint())
        });
        let name = receiver.as_ref().map_or(Lossless::Null, |r| r.name.clone().into());
        let reply_address = receiver
            .as_ref()
            .map_or(Lossless::Null, |r| Units::from(peer_address(&r.messaging_socket_path).as_str()).into());
        let transport = self.0.host.transport()?;
        let runtime = self.runtime()?;
        let policy = self.policy()?;
        let held_count = self.held()?.len();
        let unread = self.unread_count()?;
        let now = js::now_ms();
        let (idle_requests, messages) = self.with_db(|db| {
            let mut stmt = db
                .prepare("SELECT id,peer_id,direction,status FROM idle_requests WHERE expires_at>?")
                .map_err(sqlite_err)?;
            let idle = stmt
                .query_map([now], |row| {
                    let id = cell_text(row, 0);
                    let peer_id = cell_text(row, 1);
                    let direction = cell_text(row, 2);
                    let status = cell_text(row, 3);
                    Ok(object([
                        ("id", Units::from(id.as_str()).into()),
                        ("peer_id", Units::from(peer_id.as_str()).into()),
                        ("direction", Units::from(direction.as_str()).into()),
                        ("status", Units::from(status.as_str()).into()),
                    ]))
                })
                .map_err(sqlite_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            let mut msg_stmt = db
                .prepare(
                    "SELECT id,peer_id,direction,status,turn_id,drop_reason,status_reason \
                     FROM messages ORDER BY created_at DESC,rowid DESC LIMIT 20",
                )
                .map_err(sqlite_err)?;
            let msgs = msg_stmt
                .query_map([], |row| {
                    let id = cell_text(row, 0);
                    let peer_id = cell_text(row, 1);
                    let direction = cell_text(row, 2);
                    let status = cell_text(row, 3);
                    let turn_id = cell_opt_text(row, 4);
                    let drop_reason = cell_opt_text(row, 5);
                    let status_reason = cell_opt_text(row, 6);
                    Ok(object([
                        ("id", Units::from(id.as_str()).into()),
                        ("peer_id", Units::from(peer_id.as_str()).into()),
                        ("direction", Units::from(direction.as_str()).into()),
                        ("status", Units::from(status.as_str()).into()),
                        ("turn_id", opt_str(turn_id.as_deref())),
                        ("drop_reason", opt_str(drop_reason.as_deref())),
                        ("status_reason", opt_str(status_reason.as_deref())),
                    ]))
                })
                .map_err(sqlite_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            Ok((idle, msgs))
        })?;
        Ok(object([
            ("threadId", Units::from(self.0.thread_id.as_str()).into()),
            ("name", name),
            ("replyAddress", reply_address),
            ("transport", Units::from(transport.as_str()).into()),
            (
                "runtime",
                object([
                    ("status", Units::from(runtime.status.as_str()).into()),
                    ("mode", Units::from(runtime.mode.as_str()).into()),
                    ("updated_at", runtime.updated_at.map_or(Lossless::Null, |t| Lossless::Number(t as f64))),
                ]),
            ),
            ("inboundPolicy", Units::from(policy.as_str()).into()),
            ("heldCount", Lossless::Number(held_count as f64)),
            ("unreadCount", Lossless::Number(unread as f64)),
            ("idleRequests", Lossless::Array(idle_requests)),
            ("messages", Lossless::Array(messages)),
        ]))
    }

    /// Shuts down the receiver in baseline order: clear waits and timer, send end notices (if owner),
    /// withdraw outbox/registration/inbox/claim, wait for the exclusive queue, withdraw again, close database.
    pub async fn close(&self) -> io::Result<()> {
        if self.0.closing.get() {
            return Ok(());
        }
        self.0.closing.set(true);
        self.run(&format!("UPDATE runtime SET {CLEAR_WAITS} WHERE singleton=1"), [])?;
        if let Some(handle) = self.0.expiry_timer.borrow_mut().take() {
            handle.abort();
        }
        let address = if self.0.owns_receiver.get() {
            self.0.listener.borrow().as_ref().map(|inbox| inbox.address.clone())
        } else {
            None
        };
        if let Some(address) = address {
            self.finish_session(&address).await?;
        }
        self.withdraw().await?;
        self.exclusive(async {}).await;
        self.withdraw().await?;
        let _ = self.0.db.borrow_mut().take();
        Ok(())
    }

    async fn withdraw(&self) -> io::Result<()> {
        let outbound = self.0.outbound.borrow_mut().take();
        if let Some(outbound) = outbound {
            outbound.close().await?;
        }
        let registration = self.0.registration.borrow_mut().take();
        if let Some(registration) = registration {
            let _ = registration.close();
        }
        let listener = self.0.listener.borrow_mut().take();
        if let Some(listener) = listener {
            listener.close().await?;
        }
        if self.0.owns_receiver.get() {
            let pid = self.0.host.pid();
            self.run("DELETE FROM receiver WHERE singleton=1 AND pid=?", [i64::from(pid)])?;
            self.0.owns_receiver.set(false);
        }
        Ok(())
    }

    /// Expires held messages and sends final expired receipts and exited idle notices (500 ms per peer, in parallel).
    pub async fn finish_session(&self, address: &str) -> io::Result<()> {
        struct OutgoingGroup {
            peer_address: String,
            peer_start: Option<String>,
            frames: Vec<Lossless>,
            subscriptions: Vec<String>,
        }
        let mut outgoing: IndexMap<String, OutgoingGroup> = IndexMap::new();
        let mut add = |peer_address: Option<&str>, peer_start: Option<&str>, fields: Vec<(&'static str, Lossless)>| {
            let Some(peer_addr) = peer_address.filter(|a| !a.is_empty()) else { return Ok(()) };
            let mode = self.runtime()?.mode;
            let key = format!("{peer_addr}:{}", peer_start.unwrap_or(""));
            let group = outgoing.entry(key).or_insert_with(|| OutgoingGroup {
                peer_address: peer_addr.to_owned(),
                peer_start: peer_start.map(str::to_owned),
                frames: Vec::new(),
                subscriptions: Vec::new(),
            });
            let mut frame = IndexMap::new();
            frame.insert("msgV".into(), Lossless::Number(1.0));
            frame.insert("type".into(), Units::from("control").into());
            frame.insert("msg_id".into(), Units::from(random_uuid().as_str()).into());
            frame.insert("from".into(), Units::from(address).into());
            frame.insert("from_mode".into(), Units::from(mode.as_str()).into());
            let mut is_idle_notice = false;
            let mut orig_id = None;
            for (k, v) in fields {
                if k == "action" && v == Lossless::from(Units::from("peer_idle_notice")) {
                    is_idle_notice = true;
                }
                if k == "orig_msg_id"
                    && let Lossless::String(text) = &v
                {
                    orig_id = Some(text.to_string_lossy());
                }
                frame.insert(k.into(), v);
            }
            group.frames.push(Lossless::Object(frame));
            if is_idle_notice && let Some(id) = orig_id {
                group.subscriptions.push(id);
            }
            io::Result::Ok(())
        };

        for message in self.with_db(read_held)? {
            let changed =
                self.run("UPDATE messages SET status='expired' WHERE id=? AND status='held'", [&message.id])?;
            if changed > 0 && message.kind == "message" {
                add(
                    message.peer_address.as_deref(),
                    message.peer_start.as_deref(),
                    vec![
                        ("action", Units::from("peer_message_status").into()),
                        ("orig_msg_id", Units::from(message.id.as_str()).into()),
                        ("status", Units::from("expired").into()),
                    ],
                )?;
            }
        }
        if self.policy()? != Policy::Refuse {
            let subs = self.with_db(|db| {
                query_subscriptions(
                    db,
                    "SELECT * FROM idle_requests WHERE direction='in' AND status='waiting' AND expires_at>?",
                    js::now_ms(),
                )
            })?;
            for subscription in subs {
                let changed = self.run(
                    "UPDATE idle_requests SET status='submitting' WHERE id=? AND status='waiting'",
                    [&subscription.id],
                )?;
                if changed > 0 {
                    add(
                        Some(&subscription.peer_address),
                        subscription.peer_start.as_deref(),
                        vec![
                            ("action", Units::from("peer_idle_notice").into()),
                            ("orig_msg_id", Units::from(subscription.id.as_str()).into()),
                            ("state", Units::from("exited").into()),
                            ("finished_at", Lossless::Number(js::now_ms() as f64)),
                        ],
                    )?;
                }
            }
        }
        let mut tasks = Vec::with_capacity(outgoing.len());
        for group in outgoing.into_values() {
            let bridge = self.clone();
            tasks.push(spawn_local(async move {
                let sent = async {
                    let peer =
                        find_peer_process(&bridge.0.config_dir, &group.peer_address, group.peer_start.as_deref())?;
                    send_frames(
                        &bridge.0.config_dir,
                        &peer,
                        &group.frames,
                        SendOptions { timeout: Some(Duration::from_millis(500)), ..SendOptions::default() },
                    )
                    .await
                }
                .await
                .is_ok();
                let status = if sent { "sent" } else { "unknown" };
                for id in group.subscriptions {
                    bridge.run("UPDATE idle_requests SET status=? WHERE id=?", params![status, id])?;
                }
                io::Result::Ok(())
            }));
        }
        let mut first_error = None;
        for task in tasks {
            if let Ok(Err(err)) = task.await
                && first_error.is_none()
            {
                first_error = Some(err);
            }
        }
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(())
    }
}

struct BridgeOutboxHandlers(Weak<BridgeInner>);

impl OutboundHandlers for BridgeOutboxHandlers {
    fn can_write(&self, frames: &[Frame]) -> io::Result<bool> {
        let Some(inner) = self.0.upgrade() else { return Ok(false) };
        let bridge = Bridge(inner);
        if bridge.0.closing.get() {
            return Ok(false);
        }
        let has_idle_notice = frames
            .iter()
            .any(|frame| frame.kind == FrameKind::IdleNotice && frame.text("state").as_deref() == Some("idle"));
        if has_idle_notice { bridge.can_notify_idle() } else { Ok(true) }
    }

    fn on_request(&self) -> io::Result<()> {
        let Some(inner) = self.0.upgrade() else { return Ok(()) };
        Bridge(inner).schedule_expiry()
    }

    fn on_receipt(&self, receipt: &ExactReceipt) -> io::Result<usize> {
        let Some(inner) = self.0.upgrade() else { return Ok(0) };
        Bridge(inner).apply_exact_receipt(receipt)
    }
}
