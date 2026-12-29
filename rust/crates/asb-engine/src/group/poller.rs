//! The poller of one member: its sessions, its group, and its hello, each on its own timer (`createPeerPoller` of `src/machine-peers.mjs`).

use std::any::Any;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::rc::Rc;

use asb_core::js::Lossless;
use asb_core::machine_group::{AddressOk, AsbVersion, Member, port_of, text_of, valid_addresses};
use tokio::task::spawn_local;

use super::export::MemberSessions;
use super::services::{GroupTls, MemberClient, PeerCall, Timers};
use super::version::{UpdateState, UpdateStatus};
use crate::HttpError;
use crate::http::{Address, ClientError, ClientReply};
use crate::tasks::run_from_now;
use crate::usage::{Clock, LocalFuture};

const SESSIONS_PATH: &str = "/peer/v1/sessions";
const GROUP_MS: u64 = 30_000;
const BACKOFF_MS: [u64; 3] = [5_000, 10_000, 30_000];

/// What this machine knows of a member: its saved entry, with what its last hello said.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerMember {
    pub machine_id: String,
    pub name: String,
    pub fingerprint: String,
    /// The list of `{ kind, address }`.
    pub addresses: Lossless,
    pub port: u16,
    /// `None` until the first hello, when no file has a version either.
    pub version: Option<AsbVersion>,
    pub can_update: bool,
    pub update: UpdateStatus,
}

impl PeerMember {
    /// A member with its last known version.
    pub fn new(member: &Member, version: Option<AsbVersion>) -> Self {
        Self {
            machine_id: member.machine_id.clone(),
            name: member.name.clone(),
            fingerprint: member.fingerprint.clone(),
            addresses: member.addresses().clone(),
            port: member.port,
            version,
            can_update: false,
            update: UpdateStatus::default(),
        }
    }

    /// The version, empty while it is not known.
    pub fn known_version(&self) -> AsbVersion {
        self.version.clone().unwrap_or_default()
    }

    pub(super) fn build(&self) -> Option<String> {
        self.version.as_ref().map(|version| version.build.clone())
    }
}

/// The checked addresses of a list.
pub(super) fn address_list(addresses: &Lossless) -> Vec<Address> {
    let Lossless::Array(items) = addresses else { return Vec::new() };
    let address =
        |item| Some(Address { kind: text_of(Lossless::get(item, "kind"))?, address: text_of(item.get("address"))? });
    items.iter().filter_map(address).collect()
}

/// The state of a member as the last polls gave it.
#[derive(Clone, Debug)]
pub struct PollerState {
    pub member: PeerMember,
    pub is_online: bool,
    /// The time of the last good poll of the sessions, or 0.
    pub last_ok_at_ms: i64,
    pub sessions: Option<Rc<MemberSessions>>,
    pub error: String,
    /// The address that the last read-only poll proved; the relay sends its delivery there first.
    pub last_address: String,
}

impl PollerState {
    /// A GET to the member with the usual limits.
    pub fn call(&self, path: &str, tls: GroupTls) -> PeerCall {
        let PeerMember { addresses, port, fingerprint, .. } = &self.member;
        let call = PeerCall::new(address_list(addresses), *port, fingerprint, path, tls);
        PeerCall { last_address: self.last_address.clone(), ..call }
    }
}

/// What a poller needs.
pub struct PollerOptions {
    pub member: PeerMember,
    pub client: Rc<dyn MemberClient>,
    pub tls: Box<dyn Fn() -> LocalFuture<Result<GroupTls, HttpError>>>,
    pub address_ok: AddressOk,
    /// The group that the member sent.
    pub on_group: Box<dyn Fn(Lossless) -> LocalFuture<()>>,
    /// The state changed.
    pub on_change: Box<dyn Fn()>,
    /// The member removed this machine.
    pub on_removed: Box<dyn Fn()>,
    /// After each hello that the member answers, and when the member comes online.
    pub on_catch_up: Box<dyn Fn() -> LocalFuture<()>>,
    /// The query of the hello request: the current network of this machine, or empty.
    pub hello_query: Box<dyn Fn() -> LocalFuture<String>>,
    /// The time to the next hello, for the member as this poller knows it. A stopped poller asks too.
    pub hello_ms: Box<dyn Fn(&PeerMember) -> u64>,
    pub now: Clock,
    pub timers: Rc<dyn Timers>,
}

impl PollerOptions {
    /// A poller with no callbacks and a hello each minute.
    pub fn new(member: PeerMember, client: Rc<dyn MemberClient>, tls: GroupTls, address_ok: AddressOk) -> Self {
        Self {
            member,
            client,
            tls: Box::new(move || {
                let tls = tls.clone();
                Box::pin(async { Ok(tls) })
            }),
            address_ok,
            on_group: Box::new(|_| Box::pin(async {})),
            on_change: Box::new(|| {}),
            on_removed: Box::new(|| {}),
            on_catch_up: Box::new(|| Box::pin(async {})),
            hello_query: Box::new(|| Box::pin(async { String::new() })),
            hello_ms: Box::new(|_| 60_000),
            now: std::sync::Arc::new(asb_core::js::now_ms),
            timers: Rc::new(super::services::SystemTimers),
        }
    }
}

/// The poller of a member. A copy is the same poller. It needs a `LocalSet`.
#[derive(Clone)]
pub struct Poller(Rc<Inner>);

struct Inner {
    options: PollerOptions,
    state: RefCell<PollerState>,
    etag: RefCell<String>,
    failures: Cell<usize>,
    is_stopped: Cell<bool>,
    timers: RefCell<HashMap<u64, Box<dyn Any>>>,
    last_timer: Cell<u64>,
    /// The timer of the next hello. `None` while a hello runs.
    hello_timer: Cell<Option<u64>>,
}

/// `error.code || error.message`
fn error_text(error: ClientError) -> String {
    if error.code.is_empty() { error.message } else { error.code }
}

/// The update state of a hello: `{ state: 'idle' | 'running' | 'failed', error }`. An older ASB sends none.
fn update_of(value: Option<&Lossless>) -> UpdateStatus {
    let state = match text_of(value.and_then(|value| value.get("state"))).as_deref() {
        Some("running") => UpdateState::Running,
        Some("failed") => UpdateState::Failed,
        _ => return UpdateStatus::default(),
    };
    let error = match value.and_then(|value| value.get("error")) {
        Some(Lossless::String(error)) if error.len() <= 200 => error.to_string_lossy(),
        _ => String::new(),
    };
    let error = if error.contains(char::is_control) { "" } else { &*error };
    UpdateStatus { state, error: error.into() }
}

impl Poller {
    pub fn new(options: PollerOptions) -> Self {
        let state = PollerState {
            member: options.member.clone(),
            is_online: false,
            last_ok_at_ms: 0,
            sessions: None,
            error: String::new(),
            last_address: String::new(),
        };
        Self(Rc::new(Inner {
            options,
            state: state.into(),
            etag: RefCell::default(),
            failures: Cell::default(),
            is_stopped: Cell::default(),
            timers: RefCell::default(),
            last_timer: Cell::default(),
            hello_timer: Cell::default(),
        }))
    }

    pub(super) fn is(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn state(&self) -> Ref<'_, PollerState> {
        self.0.state.borrow()
    }

    pub(super) fn state_mut(&self) -> RefMut<'_, PollerState> {
        self.0.state.borrow_mut()
    }

    pub fn start(&self) {
        self.poll_hello();
        self.poll_sessions();
        self.later(GROUP_MS, Self::poll_group);
    }

    /// A stopped poller means that the member left the group, changed its pin, or the engine stopped: its kept connections close too.
    pub fn stop(&self) {
        self.0.is_stopped.set(true);
        // The end of a timer can end what the timer holds, so nothing is borrowed then.
        drop(self.0.timers.take());
        let fingerprint = self.state().member.fingerprint.clone();
        self.0.options.client.close(&fingerprint);
    }

    /// The next hello comes after the hello time from now. A hello that runs now sets its own next time.
    pub fn reschedule_hello(&self) {
        let Some(timer) = self.0.hello_timer.get() else { return };
        let timer = self.0.timers.borrow_mut().remove(&timer);
        drop(timer);
        self.plan_hello();
    }

    fn plan_hello(&self) {
        let delay_ms = (self.0.options.hello_ms)(&self.state().member);
        self.0.hello_timer.set(self.later(delay_ms, Self::poll_hello));
    }

    /// `None` after the stop.
    fn later(&self, delay_ms: u64, run: fn(&Self)) -> Option<u64> {
        if self.0.is_stopped.get() {
            return None;
        }
        let id = self.0.last_timer.get() + 1;
        self.0.last_timer.set(id);
        let poller = Rc::downgrade(&self.0);
        let run = move || {
            let Some(poller) = poller.upgrade().map(Self) else { return };
            let own = poller.0.timers.borrow_mut().remove(&id);
            if !poller.0.is_stopped.get() {
                run(&poller);
            }
            drop(own);
        };
        let timer = self.0.options.timers.set(delay_ms, Box::new(run));
        self.0.timers.borrow_mut().insert(id, timer);
        Some(id)
    }

    /// The error is the text of `state.error`.
    async fn call(&self, path: &str) -> Result<ClientReply, String> {
        let options = &self.0.options;
        let tls = (options.tls)().await.map_err(|error| error.message)?;
        let call = self.state().call(path, tls);
        let etag = if path == SESSIONS_PATH { self.0.etag.borrow().clone() } else { String::new() };
        let reply = options.client.request(PeerCall { etag, ..call }).await.map_err(error_text)?;
        if !reply.address.is_empty() {
            self.state_mut().last_address.clone_from(&reply.address);
        }
        // The member removed this machine: poll no more.
        if reply.status == 410 {
            if !self.0.is_stopped.get() {
                self.stop();
                (options.on_removed)();
            }
            return Err("removed".into());
        }
        Ok(reply)
    }

    fn poll_sessions(&self) {
        let poller = self.clone();
        spawn_local(async move {
            let result = poller.read_sessions().await;
            let is_changed = poller.keep_result(result);
            if poller.0.is_stopped.get() {
                return;
            }
            if is_changed {
                (poller.0.options.on_change)();
            }
            let delay_ms = match poller.0.failures.get() {
                0 => {
                    let state = poller.state();
                    state.sessions.as_ref().map_or(5_000, |sessions| sessions.refresh_interval_ms.max(2_000).into())
                }
                failures => BACKOFF_MS[failures.min(BACKOFF_MS.len()) - 1],
            };
            poller.later(delay_ms, Self::poll_sessions);
        });
    }

    /// `true` when the member sent a new list.
    async fn read_sessions(&self) -> Result<bool, String> {
        let reply = self.call(SESSIONS_PATH).await?;
        match reply.status {
            200 => {
                let machine_id = self.state().member.machine_id.clone();
                let sessions = MemberSessions::read(&reply.body, &machine_id).ok_or("invalid-reply")?;
                self.state_mut().sessions = Some(Rc::new(sessions));
                self.0.etag.replace(reply.etag);
                Ok(true)
            }
            304 => Ok(false),
            status => Err(format!("http-{status}")),
        }
    }

    /// `true` when the board changes.
    fn keep_result(&self, result: Result<bool, String>) -> bool {
        match result {
            Ok(is_new) => {
                self.0.failures.set(0);
                let was_online = {
                    let mut state = self.state_mut();
                    state.last_ok_at_ms = (self.0.options.now)();
                    state.error.clear();
                    std::mem::replace(&mut state.is_online, true)
                };
                if !was_online {
                    spawn_local((self.0.options.on_catch_up)());
                }
                is_new || !was_online
            }
            Err(error) => {
                self.0.failures.set(self.0.failures.get() + 1);
                let mut state = self.state_mut();
                state.error = error;
                let goes_offline = self.0.failures.get() >= 3 && state.is_online;
                if goes_offline {
                    state.is_online = false;
                }
                goes_offline
            }
        }
    }

    fn poll_group(&self) {
        let poller = self.clone();
        spawn_local(async move {
            if let Ok(reply) = poller.call("/peer/v1/group").await
                && reply.status == 200
                && !poller.0.is_stopped.get()
            {
                (poller.0.options.on_group)(reply.body).await;
            }
            poller.later(GROUP_MS, Self::poll_group);
        });
    }

    fn poll_hello(&self) {
        self.0.hello_timer.set(None);
        let poller = self.clone();
        // The first hello has the network from before the listener that the start of the group opens directly after it.
        let query = run_from_now((poller.0.options.hello_query)());
        spawn_local(async move {
            let query = query.await;
            if let Ok(reply) = poller.call(&format!("/peer/v1/hello{query}")).await
                && poller.keep_hello(&reply)
                && !poller.0.is_stopped.get()
            {
                (poller.0.options.on_catch_up)().await;
            }
            poller.plan_hello();
        });
    }

    /// `true` for a good hello of this member.
    fn keep_hello(&self, reply: &ClientReply) -> bool {
        let value = &reply.body;
        let member = &mut self.state_mut().member;
        if reply.status != 200 || text_of(value.get("machineId")).as_deref() != Some(&*member.machine_id) {
            return false;
        }
        member.version = Some(AsbVersion::of(Some(value)));
        member.can_update = value.get("canUpdate") == Some(&Lossless::Bool(true));
        member.update = update_of(value.get("update"));
        // The addresses stay in memory only, until the saved entry of the member changes.
        let addresses =
            value.get("addresses").filter(|addresses| valid_addresses(Some(addresses), self.0.options.address_ok));
        if let Some((addresses, port)) = addresses.zip(port_of(value.get("port"))) {
            member.addresses = addresses.clone();
            member.port = port;
        }
        true
    }
}
