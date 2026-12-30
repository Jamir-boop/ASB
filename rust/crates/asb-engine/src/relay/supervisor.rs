//! Plan 16.1, 17.6: runs the relay while this Linux or Windows machine shares a group with another active member, and keeps the peer lists of the
//! members.

use std::cell::{Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use asb_bridge::relay::server::{EngineCall, RelayConfig};
use asb_core::claude::registry::ClaudeRegistry;
use asb_core::folder::is_file;
use asb_core::js::{self, Lossless};
use asb_core::machine_group::{object, text};
use asb_core::path::{join, win32};
use asb_core::platform::{Env, Platform, current_env, env_text};
use asb_core::platform_paths::{find_executable, runtime_dir};
use asb_core::program::log_error;
use tokio::sync::Mutex;
use tokio::task::{AbortHandle, JoinHandle, spawn_blocking, spawn_local};
use tokio::time::{sleep, timeout};

use super::checks::{Peer, peer_list};
use super::outbox::OutboxError;
use super::process::{RelayCall, RunningRelay, as_engine_task, start_relay};
use super::routes::{Attempts, OnDemandRow};
use crate::HttpError;
use crate::group::{GroupTls, MachineGroup, MemberClient, PollerState};
use crate::load::join_all;
use crate::targets::Binding;
use crate::tasks::{run_from_now, run_to_end};
use crate::usage::{Clock, LocalFuture};

const LIST_MS: u64 = 5_000;
const LIST_STALE_MS: i64 = 15_000;
const CHECK_MS: u64 = 30_000;
/// The relay reads its homes and the peers of the members again after this time.
const REFRESH_MS: u64 = 5_000;
const RELAY_LIST_MS: u64 = 3_000;
/// The limits nest (`bridge/PROTOCOL-COVERAGE.md`): the relay writes to the target in at most 5 s plus a 150 ms flush, the receiver waits this
/// time for its relay, and the sender waits `MEMBER_POST_MS` for the member.
pub(super) const RELAY_DELIVER_MS: i64 = 8_000;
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
pub type StartRelay = Box<dyn Fn(RelayConfig) -> LocalFuture<io::Result<RunningRelay>>>;

/// The settings of the relay. `new` has the values of the engine; tests change single members.
pub struct RelayOptions {
    pub home: String,
    /// The relay asks this engine for the homes and the remote peers, and gives it the messages for a member and the receipts.
    pub engine: EngineCall,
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
    /// The placeholder that each proxy row of the relay runs. Empty: `cat` from PATH.
    pub cat_path: String,
    pub now: Clock,
    pub log: Box<dyn Fn(&str)>,
    pub stop_ms: u64,
}

impl RelayOptions {
    pub fn new(
        home: &str,
        engine: EngineCall,
        group: Rc<dyn RelayGroup>,
        client: Rc<dyn MemberClient>,
        binder: Rc<dyn TargetBinder>,
        registry: Arc<ClaudeRegistry>,
        for_answers: Box<dyn Fn() -> LocalFuture<bool>>,
    ) -> Self {
        let (env, platform) = (current_env(), Platform::CURRENT);
        let cat_path = if platform.is_windows() { findstr(&env) } else { String::new() };
        Self {
            home: home.to_owned(),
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
    NotRunning,
}

impl RelayStatus {
    pub fn to_json(&self) -> Lossless {
        let state = match self {
            Self::Running => "running",
            Self::NotRunning => "not-running",
        };
        object([("state", text(state))])
    }
}

/// A call to the relay that gave no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayError {
    pub message: String,
    /// 400 for a call that the relay refused before any write.
    pub status: Option<u16>,
}

impl RelayError {
    pub(super) fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), status: None }
    }

    /// The relay refused the call before any write.
    pub(super) fn is_refusal(&self) -> bool {
        self.status == Some(400)
    }
}

impl fmt::Display for RelayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RelayError {}

/// The relay of now.
struct RelayChild {
    id: u64,
    call: RelayCall,
    stop: Box<dyn Fn()>,
    /// Its work to its end.
    run: JoinHandle<()>,
}

pub(super) struct PeerList {
    pub at_ms: i64,
    pub peers: Vec<Peer>,
}

#[derive(Default)]
pub(super) struct State {
    child: Option<RelayChild>,
    last_id: u64,
    /// The start that runs now.
    starting: Option<AbortHandle>,
    is_stopped: bool,
    /// The log has the failure of the checks since the last good start.
    has_failed: bool,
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
        self.state().child.is_some()
    }

    pub fn status(&self) -> RelayStatus {
        if self.is_running() { RelayStatus::Running } else { RelayStatus::NotRunning }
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
            if let Err(error) = relay.check_now().await
                && !std::mem::replace(&mut relay.state_mut().has_failed, true)
            {
                (relay.options().log)(&format!("{CHECK_FAILED} {error}"));
            }
        })
    }

    async fn check_now(&self) -> io::Result<()> {
        if self.state().is_stopped {
            return Ok(());
        }
        if !self.wanted().await? {
            self.end().await;
            return Ok(());
        }
        let can_start = {
            let state = self.state();
            state.child.is_none() && !state.is_stopped
        };
        if can_start { self.launch().await } else { Ok(()) }
    }

    /// Each condition holds.
    async fn wanted(&self) -> io::Result<bool> {
        let options = self.options();
        // A phone answer or message needs the relay with no other member: it writes into a local Desktop session.
        let for_phone = self.others().is_empty() && (options.for_answers)().await;
        let is_known = matches!(options.platform, Platform::Linux | Platform::Windows);
        if !is_known || (self.others().is_empty() && !for_phone) {
            return Ok(false);
        }
        let (env, platform) = (options.env.clone(), options.platform);
        let cat_path = options.cat_path.clone();
        let search = spawn_blocking(move || {
            let cat = if cat_path.is_empty() { find_executable("cat", platform, &env)? } else { Some(cat_path) };
            Ok(cat.is_some_and(|cat| is_file(&cat)))
        });
        search.await?
    }

    async fn launch(&self) -> io::Result<()> {
        let options = self.options();
        let start = (options.start)(RelayConfig {
            relay_dir: join(&[&runtime_dir(&options.env, options.platform, &options.home), "relay"]),
            env: options.env.clone(),
            platform: options.platform,
            refresh_ms: REFRESH_MS,
            engine: as_engine_task(options.engine.clone()),
        });
        // A task of its own: a stop ends the start, which can wait 30 s for the homes.
        let start = spawn_local(start);
        self.state_mut().starting = Some(start.abort_handle());
        let started = start.await;
        let mut state = self.state_mut();
        state.starting = None;
        // The rows come later, so a relay that nobody runs leaves nothing.
        if state.is_stopped {
            return Ok(());
        }
        let RunningRelay { call, stop, ended } = started??;
        state.last_id += 1;
        let id = state.last_id;
        let relay = self.clone();
        let run = spawn_local(async move {
            ended.await;
            relay.ended(id);
        });
        state.child = Some(RelayChild { id, call, stop, run });
        state.has_failed = false;
        drop(state);
        let relay = self.clone();
        spawn_local(async move { relay.keep_lists(id).await });
        Ok(())
    }

    /// The end of the relay with this number. An end that the supervisor wants took the child away before. This one is a fault, with its text in the
    /// log, and a later check starts the next relay.
    fn ended(&self, id: u64) {
        let ended = self.state_mut().child.take_if(|child| child.id == id);
        if ended.is_some() {
            self.state_mut().lists.clear();
        }
    }

    /// Ends the relay of now and waits until its rows are gone.
    async fn end(&self) {
        let child = self.state_mut().child.take();
        let Some(RelayChild { call, stop, mut run, .. }) = child else { return };
        self.state_mut().lists.clear();
        stop();
        if timeout(Duration::from_millis(self.options().stop_ms), &mut run).await.is_err() {
            run.abort();
            let _ = run.await;
        }
        // The last holders of the relay: its other tasks end here.
        drop((call, stop));
    }

    pub fn stop(&self) -> LocalFuture<()> {
        let mut state = self.state_mut();
        state.is_stopped = true;
        for task in [state.checks.take(), state.starting.take()].into_iter().flatten() {
            task.abort();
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

    /// One call to the relay. The time limit ends only the wait: the relay goes on, because a session must not get half a message.
    pub async fn relay_request(
        &self,
        path: &'static str,
        body: Option<&Lossless>,
        timeout_ms: Option<i64>,
    ) -> Result<Lossless, RelayError> {
        let reply = self.state().child.as_ref().map(|child| (child.call)(path, body.cloned()));
        let reply = reply.ok_or_else(|| RelayError::new(NOT_RUNNING))?;
        let usual = if body.is_some() { RELAY_DELIVER_MS.unsigned_abs() } else { RELAY_LIST_MS };
        let total = Duration::from_millis(timeout_ms.map_or(usual, |ms| ms.max(1).unsigned_abs()));
        match timeout(total, reply).await {
            Ok(Ok(Some(reply))) => Ok(reply),
            Ok(Ok(None)) => {
                Err(RelayError { status: Some(400), ..RelayError::new("The message relay refused the request.") })
            }
            Ok(Err(error)) => Err(RelayError::new(format!("The message relay failed: {error}"))),
            Err(_) => Err(RelayError::new("The message relay did not answer.")),
        }
    }
}
