//! Plan 16.1, 17.6: runs the relay program while this Linux or Windows machine shares a group with another active member, and keeps the peer lists of the
//! members.

use std::any::Any;
use std::cell::{Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use asb_core::claude::registry::ClaudeRegistry;
use asb_core::folder::is_file;
use asb_core::js::{self, Lossless};
use asb_core::machine_group::{object, text};
use asb_core::path::{join, win32};
use asb_core::platform::{Env, Platform, current_env, env_text};
use asb_core::platform_paths::{find_executable, runtime_dir};
use asb_core::process::error_code;
use asb_core::program::log_error;
use hyper::body::Bytes;
use tokio::sync::Mutex;
use tokio::task::{AbortHandle, spawn_blocking, spawn_local};
use tokio::time::sleep;

use super::checks::{Peer, peer_list};
use super::outbox::OutboxError;
use super::process::{
    EndSignal, RelayCommand, RelayProcess, RelayProgram, RelayServer, first_line, parse_line, relay_program,
    start_relay,
};
use super::routes::{Attempts, OnDemandRow};
use crate::HttpError;
use crate::group::{GroupTls, MachineGroup, MemberClient, PollerState};
use crate::http::{Call, Limits, Target, send};
use crate::load::join_all;
use crate::targets::Binding;
use crate::tasks::{run_from_now, run_to_end};
use crate::usage::{Clock, LocalFuture, Shared};

const LIST_MS: u64 = 5_000;
const LIST_STALE_MS: i64 = 15_000;
const CHECK_MS: u64 = 30_000;
const RELAY_LIST_MS: u64 = 3_000;
/// The limits nest (`bridge/PROTOCOL-COVERAGE.md`): the relay writes to the target in at most 5 s plus a 150 ms flush, the receiver waits this
/// time for its relay, and the sender waits `MEMBER_POST_MS` for the member.
pub(super) const RELAY_DELIVER_MS: i64 = 8_000;
const RESTARTS: usize = 5;
const RESTART_WINDOW_MS: i64 = 600_000;
/// Why the relay does not start again.
pub const RELAY_LIMIT: &str = "5 restarts in 10 minutes";
pub const RELAY_STOPPED: &str = "ASB: the message relay stopped after 5 restarts in 10 minutes.";
const CHECK_FAILED: &str = "ASB cannot check the message relay.";
const NOT_RUNNING: &str = "The message relay is not running.";

/// What the relay needs of the machine group.
pub trait RelayGroup {
    /// The ID of this machine, or empty with no group.
    fn self_id(&self) -> String;
    fn self_name(&self) -> String;
    /// The other machines, in the order of the members.
    fn members(&self) -> Vec<PollerState>;
    fn tls(&self) -> LocalFuture<Result<GroupTls, HttpError>>;
}

impl RelayGroup for MachineGroup {
    fn self_id(&self) -> String {
        self.own().map(|own| own.machine_id).unwrap_or_default()
    }

    fn self_name(&self) -> String {
        self.self_name()
    }

    fn members(&self) -> Vec<PollerState> {
        self.pollers().iter().map(|poller| poller.state().clone()).collect()
    }

    fn tls(&self) -> LocalFuture<Result<GroupTls, HttpError>> {
        let group = self.clone();
        Box::pin(async move { group.tls().await })
    }
}

/// Which closed local Claude Desktop sessions a bind takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// One that the engine can wake for the deliver is ready too. Nothing starts here.
    IfPossible,
    /// The engine can wake it, only in this time before the relay write.
    WithinMs(i64),
}

/// One bind of a session on this machine for a member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindRequest {
    pub reference: String,
    pub message_id: String,
    pub remaining_ms: i64,
    pub wake: Wake,
}

/// The binding of the receiving engine (`bindMemberTarget` of the server). The error is the code of its refusal, or empty for a fault.
pub trait TargetBinder {
    fn bind(&self, request: BindRequest) -> LocalFuture<Result<Binding, &'static str>>;
}

/// Writes one receipt to the outbox of a task: its inbox, the request, and its config folder.
pub type WriteReceipt = Box<dyn Fn(Option<String>, Lossless, String) -> LocalFuture<Result<(), OutboxError>>>;

/// Starts the relay: `start_relay` outside tests.
pub type StartRelay = Box<dyn Fn(&RelayCommand) -> io::Result<RelayProcess>>;

/// This engine for the relay. It has the source token, so it has no `Debug`.
pub struct RelayEngine {
    pub port: u16,
    pub source_token: String,
    /// The folder of the ASB package.
    pub root: String,
    pub home: String,
}

/// The settings of the relay. `new` has the values of the engine; tests change single members.
pub struct RelayOptions {
    pub engine: RelayEngine,
    pub group: Rc<dyn RelayGroup>,
    /// The client of the group: its kept connections serve the peer lists too.
    pub client: Rc<dyn MemberClient>,
    pub binder: Rc<dyn TargetBinder>,
    /// The records of the Claude homes.
    pub registry: Arc<ClaudeRegistry>,
    /// The phone paths (contracts P2a and P2): the relay also runs with no other member while this is true.
    pub for_answers: Box<dyn Fn() -> LocalFuture<bool>>,
    pub env: Env,
    pub platform: Platform,
    pub start: StartRelay,
    /// `None`: the outbox socket, or on Windows the relay.
    pub write_receipt: Option<WriteReceipt>,
    /// The placeholder that each proxy row of the relay runs (`bridge/src/relay.ts`). Empty: `cat` from PATH.
    pub cat_path: String,
    pub now: Clock,
    pub log: Box<dyn Fn(&str)>,
    pub first_line_ms: u64,
    pub stop_ms: u64,
}

impl RelayOptions {
    pub fn new(
        engine: RelayEngine,
        group: Rc<dyn RelayGroup>,
        client: Rc<dyn MemberClient>,
        binder: Rc<dyn TargetBinder>,
        registry: Arc<ClaudeRegistry>,
        for_answers: Box<dyn Fn() -> LocalFuture<bool>>,
    ) -> Self {
        let (env, platform) = (current_env(), Platform::CURRENT);
        let cat_path = if platform.is_windows() { findstr(&env) } else { String::new() };
        Self {
            engine,
            group,
            client,
            binder,
            registry,
            for_answers,
            env,
            platform,
            start: Box::new(start_relay),
            write_receipt: None,
            cat_path,
            now: Arc::new(js::now_ms),
            log: Box::new(log_error),
            first_line_ms: 10_000,
            stop_ms: 2_000,
        }
    }
}

/// The placeholder on Windows.
pub fn findstr(env: &Env) -> String {
    let root = env_text(env, "SystemRoot");
    win32::join(&[if root.is_empty() { r"C:\Windows" } else { root }, "System32", "findstr.exe"])
}

/// Why the relay runs or not, for `GET /api/group`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayStatus {
    Running,
    /// After too many restarts.
    Stopped,
    NotRunning,
}

impl RelayStatus {
    pub fn to_json(&self) -> Lossless {
        let state = match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::NotRunning => "not-running",
        };
        object([("state", text(state))])
    }
}

/// A request to the relay that gave no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayError {
    /// `relay-unavailable`, or the code of a system error.
    pub code: String,
    pub message: String,
    /// The HTTP status when it is not 200.
    pub status: Option<u16>,
}

impl RelayError {
    pub(super) fn new(message: impl Into<String>) -> Self {
        Self { code: "relay-unavailable".into(), message: message.into(), status: None }
    }

    /// The relay refused the request before any write, or it is an older relay without the route.
    pub(super) fn is_refusal(&self) -> bool {
        matches!(self.status, Some(400 | 401 | 404))
    }
}

impl fmt::Display for RelayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RelayError {}

/// The relay process of now.
struct RelayChild {
    id: u64,
    input: Box<dyn Any>,
    signal: Box<dyn Fn(EndSignal)>,
    exit: Shared<()>,
}

pub(super) struct PeerList {
    pub at_ms: i64,
    pub peers: Vec<Peer>,
}

#[derive(Default)]
pub(super) struct State {
    child: Option<RelayChild>,
    last_id: u64,
    pub server: Option<RelayServer>,
    is_stopped: bool,
    is_blocked: bool,
    /// The times of the last restarts.
    restarts: Vec<i64>,
    checks: Option<AbortHandle>,
    /// By machine ID.
    pub lists: HashMap<String, PeerList>,
    pub attempts: Attempts,
    /// The on-demand proxy rows, least recently used first. No text.
    pub on_demand: Vec<OnDemandRow>,
}

struct Inner {
    options: RelayOptions,
    state: RefCell<State>,
    /// One check at a time, in the order of the calls.
    checking: Rc<Mutex<()>>,
}

/// The supervisor of the relay. A clone is the same one.
#[derive(Clone)]
pub struct RelaySupervisor(Rc<Inner>);

impl RelaySupervisor {
    pub fn new(options: RelayOptions) -> Self {
        Self(Rc::new(Inner { options, state: RefCell::default(), checking: Rc::default() }))
    }

    pub(super) fn options(&self) -> &RelayOptions {
        &self.0.options
    }

    pub(super) fn state(&self) -> Ref<'_, State> {
        self.0.state.borrow()
    }

    pub(super) fn state_mut(&self) -> RefMut<'_, State> {
        self.0.state.borrow_mut()
    }

    pub(super) fn now(&self) -> i64 {
        (self.options().now)()
    }

    /// The members that are not this machine.
    pub(super) fn others(&self) -> Vec<PollerState> {
        let own = self.options().group.self_id();
        self.options().group.members().into_iter().filter(|state| state.member.machine_id != own).collect()
    }

    pub(super) fn member(&self, machine_id: &str) -> Option<PollerState> {
        self.others().into_iter().find(|state| state.member.machine_id == machine_id)
    }

    /// The member answers, and its list is not too old.
    pub(super) fn has_current_list(&self, member: &PollerState) -> bool {
        let now = self.now();
        let is_current = |list: &PeerList| now - list.at_ms <= LIST_STALE_MS;
        member.is_online && self.state().lists.get(&member.member.machine_id).is_some_and(is_current)
    }

    pub fn is_running(&self) -> bool {
        self.state().server.is_some()
    }

    pub fn status(&self) -> RelayStatus {
        let state = self.state();
        if state.server.is_some() {
            RelayStatus::Running
        } else if state.is_blocked {
            RelayStatus::Stopped
        } else {
            RelayStatus::NotRunning
        }
    }

    /// The first check, and one each 30 s.
    pub fn start(&self) -> LocalFuture<()> {
        let relay = self.clone();
        let checks = spawn_local(async move {
            loop {
                sleep(Duration::from_millis(CHECK_MS)).await;
                drop(relay.check());
            }
        });
        let mut state = self.state_mut();
        state.is_stopped = false;
        state.checks = Some(checks.abort_handle());
        drop(state);
        self.check()
    }

    /// At engine start, on each group change, and every 30 s. It goes on when its caller goes away. It sees the switches and the listeners of the call:
    /// the gateway tells a new switch directly before it closes them.
    pub fn check(&self) -> LocalFuture<()> {
        let relay = self.clone();
        run_from_now(async move {
            let _turn = relay.0.checking.lock().await;
            if relay.check_now().await.is_err() {
                (relay.options().log)(CHECK_FAILED);
            }
        })
    }

    async fn check_now(&self) -> io::Result<()> {
        if self.state().is_stopped {
            return Ok(());
        }
        let program = self.wanted().await?;
        let Some((program, args)) = program else {
            {
                let mut state = self.state_mut();
                state.is_blocked = false;
                state.restarts.clear();
            }
            self.end().await;
            return Ok(());
        };
        let can_start = {
            let now = self.now();
            let mut state = self.state_mut();
            if state.is_blocked {
                state.restarts.retain(|time| now - time < RESTART_WINDOW_MS);
                if state.restarts.len() < RESTARTS {
                    state.is_blocked = false;
                }
            }
            state.child.is_none() && !state.is_blocked && !state.is_stopped
        };
        if can_start { self.launch(program, args).await } else { Ok(()) }
    }

    /// The program and its arguments when each condition holds.
    async fn wanted(&self) -> io::Result<Option<(String, Vec<String>)>> {
        let options = self.options();
        // A phone answer or message needs the relay with no other member: it writes into a local Desktop session.
        let for_phone = self.others().is_empty() && (options.for_answers)().await;
        let is_known = matches!(options.platform, Platform::Linux | Platform::Windows);
        let is_ready = is_known && (!self.others().is_empty() || for_phone);
        let program = if is_ready { self.find_program().await? } else { RelayProgram::Missing };
        match program {
            RelayProgram::Found { program, args } => Ok(Some((program, args))),
            RelayProgram::Missing => Ok(None),
        }
    }

    async fn find_program(&self) -> io::Result<RelayProgram> {
        let options = self.options();
        let (env, platform) = (options.env.clone(), options.platform);
        let cat_path = options.cat_path.clone();
        let search = spawn_blocking(move || {
            let has_placeholder = || {
                let cat = if cat_path.is_empty() { find_executable("cat", platform, &env)? } else { Some(cat_path) };
                Ok(cat.is_some_and(|cat| is_file(&cat)))
            };
            relay_program(has_placeholder)
        });
        search.await?
    }

    async fn launch(&self, program: String, args: Vec<String>) -> io::Result<()> {
        let options = self.options();
        let RelayEngine { port, source_token, home, .. } = &options.engine;
        let relay_dir = join(&[&runtime_dir(&options.env, options.platform, home), "relay"]);
        let mut env = options.env.clone();
        // Bun starts one GC marker thread per core and each wakes about 8 times a second; the relay heap is small.
        env.insert("BUN_JSC_numberOfGCMarkers".into(), "1".into());
        env.insert("ASB_ENGINE_URL".into(), format!("http://127.0.0.1:{port}"));
        env.insert("ASB_SOURCE_TOKEN".into(), source_token.clone());
        env.insert("ASB_RELAY_DIR".into(), relay_dir);
        let process = match (options.start)(&RelayCommand { program, args, env }) {
            Ok(process) => process,
            // Node.js gives these as an `error` event, which counts as an exit, and throws the others.
            Err(error) if matches!(&*error_code(&error), "EACCES" | "EAGAIN" | "EMFILE" | "ENFILE" | "ENOENT") => {
                // With no free file handle, Node.js gives the child no `stdin`, so the check fails too.
                if matches!(&*error_code(&error), "EMFILE" | "ENFILE") {
                    (options.log)(CHECK_FAILED);
                }
                self.restart();
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let RelayProcess { input, mut output, exit, signal } = process;
        let id = {
            let mut state = self.state_mut();
            state.last_id += 1;
            state.last_id
        };
        let relay = self.clone();
        let exit = Shared::spawn(async move {
            let code = exit.await;
            relay.exited(id, code);
        });
        self.state_mut().child = Some(RelayChild { id, input, signal, exit });
        let line = first_line(&mut output, Duration::from_millis(options.first_line_ms)).await;
        // Later output is read and thrown away, so the pipe never fills.
        spawn_local(async move { tokio::io::copy(&mut output, &mut tokio::io::sink()).await });
        let mut state = self.state_mut();
        let Some(child) = state.child.as_ref().filter(|child| child.id == id) else { return Ok(()) };
        let Some(server) = parse_line(&line) else {
            (child.signal)(EndSignal::Kill);
            return Ok(());
        };
        state.server = Some(server);
        drop(state);
        let relay = self.clone();
        spawn_local(async move { relay.keep_lists(id).await });
        Ok(())
    }

    /// The exit of the relay with this number. An end that the supervisor wants took the child away before.
    fn exited(&self, id: u64, code: Option<i32>) {
        let ended = self.state_mut().child.take_if(|child| child.id == id);
        if ended.is_none() {
            return;
        }
        self.forget_relay();
        if code != Some(0) {
            self.restart();
        }
    }

    fn forget_relay(&self) {
        let mut state = self.state_mut();
        state.server = None;
        state.lists.clear();
    }

    fn restart(&self) {
        let now = self.now();
        let mut state = self.state_mut();
        if state.is_stopped {
            return;
        }
        state.restarts.retain(|time| now - time < RESTART_WINDOW_MS);
        if state.restarts.len() >= RESTARTS {
            if !std::mem::replace(&mut state.is_blocked, true) {
                drop(state);
                (self.options().log)(RELAY_STOPPED);
            }
            return;
        }
        state.restarts.push(now);
        drop(state);
        drop(self.check());
    }

    /// Ends the relay of now and waits for its exit.
    async fn end(&self) {
        let child = self.state_mut().child.take();
        let Some(RelayChild { input, signal, exit, .. }) = child else { return };
        self.forget_relay();
        let mut input = Some(input);
        // Windows has no SIGTERM: the end of stdin stops the relay, which removes its rows (plan 17.6).
        if self.options().platform.is_windows() {
            input = None;
        } else {
            signal(EndSignal::Term);
        }
        let mut exit = std::pin::pin!(exit.wait());
        if tokio::time::timeout(Duration::from_millis(self.options().stop_ms), &mut exit).await.is_err() {
            signal(EndSignal::Kill);
            exit.await;
        }
        drop(input);
    }

    pub fn stop(&self) -> LocalFuture<()> {
        let mut state = self.state_mut();
        state.is_stopped = true;
        if let Some(checks) = state.checks.take() {
            checks.abort();
        }
        drop(state);
        let relay = self.clone();
        run_to_end(async move {
            relay.end().await;
            drop(relay.0.checking.lock().await);
        })
    }

    /// Reads the peer lists while the relay with this number runs, 5 s after the end of the last read.
    async fn keep_lists(&self, id: u64) {
        let is_current = || self.state().child.as_ref().is_some_and(|child| child.id == id);
        while is_current() {
            self.poll_lists().await;
            sleep(Duration::from_millis(LIST_MS)).await;
        }
    }

    async fn poll_lists(&self) {
        let options = self.options();
        let Ok(tls) = options.group.tls().await else { return };
        // An offline member's list is not used, and its address timeouts would delay the lists of online members.
        let members = self.others().into_iter().filter(|state| state.is_online);
        join_all(members.map(|state| {
            let reply = options.client.request(state.call("/peer/v1/peers", tls.clone()));
            async move {
                let peers =
                    reply.await.ok().filter(|reply| reply.status == 200).and_then(|reply| peer_list(&reply.body));
                if let Some(peers) = peers {
                    let list = PeerList { at_ms: self.now(), peers };
                    self.state_mut().lists.insert(state.member.machine_id, list);
                }
            }
        }))
        .await;
    }

    /// One request to the relay: a POST with a body, else a GET. One total deadline: a relay that sends headers and then stalls fails too.
    pub async fn relay_request(
        &self,
        path: &str,
        body: Option<&Lossless>,
        timeout_ms: Option<i64>,
    ) -> Result<Lossless, RelayError> {
        let server = self.state().server.clone().ok_or_else(|| RelayError::new(NOT_RUNNING))?;
        let mut headers = vec![("authorization", format!("Bearer {}", server.token))];
        if body.is_some() {
            headers.push(("content-type", "application/json".into()));
        }
        let usual = if body.is_some() { RELAY_DELIVER_MS.unsigned_abs() } else { RELAY_LIST_MS };
        let total = Duration::from_millis(timeout_ms.map_or(usual, |ms| ms.max(1).unsigned_abs()));
        let call = Call {
            method: if body.is_some() { "POST" } else { "GET" },
            path: path.to_owned(),
            headers,
            body: body.map(|body| Bytes::from(js::stringify_lossless(body))),
            limits: Limits { total: Some(total), ..Limits::default() },
        };
        let reply = async {
            let mut reply = send(&Target::loopback(server.port), call).await?;
            let bytes = reply.bytes(usize::MAX).await?;
            Ok((reply.status, bytes))
        };
        let (status, bytes) = reply.await.map_err(|error: crate::http::ClientError| match &*error.code {
            "timeout" => RelayError::new("The message relay did not answer."),
            _ => RelayError { code: error.code, message: error.message, status: None },
        })?;
        if status != 200 {
            let message = format!("The message relay answered HTTP {status}.");
            return Err(RelayError { status: Some(status), ..RelayError::new(message) });
        }
        js::read_lossless(&String::from_utf8_lossy(&bytes))
            .map_err(|_| RelayError::new("The message relay sent invalid JSON."))
    }
}
