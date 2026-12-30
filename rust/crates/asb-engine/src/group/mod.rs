//! The machine group: one object owns `group.json`, the invite, the join and leave flows, the pollers of the members, and the member routes of the
//! gateway (`createMachineGroup` of `src/machine-group.mjs`).
//!
//! The state is on the thread of the `LocalSet`; the files are on blocking threads. One queue holds all changes of the group.

use std::cell::{Cell, OnceCell, Ref, RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use asb_core::agy::screen::AGY_NO_FORM;
use asb_core::js::{self, Lossless, Units};
use asb_core::limits::MAX_ACTIVITY_BYTES;
use asb_core::machine_group::{
    AddressOk, AsbVersion, Group, GroupSettings, Invite, JoinLink, LoadedGroup, MAX_MEMBERS, MAX_PHONES, Member,
    MemberVersions, Own, has_fields, is_text, join_addresses, load_group, load_member_versions, machine_id_of,
    network_text, object, phone_value, port_of, port_of_text, removed_phone_value, removed_value, save_group,
    save_member_versions, split_addresses, text, text_of, valid_addresses, valid_peer_address,
};
use asb_core::names::{suggest_name, valid_name};
use asb_core::phone_files::{ClaimedFile, FILE_MISSING, read_claimed_file, valid_file_id};
use asb_core::program::log_error;
use asb_core::requests::REPLACED_ERROR;
use asb_core::row::{Row, key};
use asb_core::uri::encode_component;
use asb_core::usage::buckets::Period;
use serde_json::json;
use tokio::sync::{Mutex, oneshot};
use tokio::task::spawn_local;
use tokio::time::Instant;

use crate::HttpError;
use crate::board::Board;
use crate::board_sync::{BoardReply, MemberCall as SyncCall, SyncGroup};
use crate::gateway::{ChatRequest, GroupEngine, GroupPhone, OptionalRoute, PeerReply, PeerRoutes, TextReply};
use crate::http::{Address, ClientError, ClientReply};
use crate::load::join_all;
use crate::ordered::OrderedMap;
use crate::targets::{GroupMember, NATIVE_UNAVAILABLE, NATIVE_UNAVAILABLE_LINUX};
use crate::tasks::{blocking, run_to_end};
use crate::usage::{Clock, LocalFuture, Shared};

mod activity;
mod export;
mod merge;
mod poller;
mod services;
pub mod version;

pub use asb_core::machine_group as store;

pub use activity::{ActivityReply, MemberReport};
pub use export::{ExportBody, LocalExport, MemberRow, MemberSessions, PhoneAnswerFlags, PhoneMessageFlags};
pub use merge::{OFFLINE_KEEP_MS, PeerRows, merge_peer_rows};
pub use poller::{PeerMember, Poller, PollerOptions, PollerState};
pub use services::*;

use poller::address_list;
use version::{MAX_PACKAGE_BYTES, NEWEST, UPDATE_MS, UPDATE_RUNS, UpdateState, UpdateStatus, newer_asb, system_name};

const NETWORK_OFF: &str = "Turn on network access first: asb network enable <address>.";
const NO_GROUP: &str = "This machine is not in a group.";
const NO_ROUTE: &str = "Route is not available.";
const NOT_CONFIRMED: &str = "Not confirmed. Try again: the session gets it only once.";
const NOT_PHONE_ROW: &str = "This session cannot get messages from the phone.";
/// The first member that answers in this time learns of a leave; more members get it only while no answer came.
const LEAVE_MS: u64 = 4_000;
/// The uploads and the send of a message stay inside the 30 s proxy timeout of the phone gateway.
const FILE_MESSAGE_MS: u64 = 28_000;
const MESSAGE_MS: u64 = 25_000;
/// A fresh scan or agy typing can take longer than the default peer timeout.
const ANSWER_MS: u64 = 25_000;
const ACTIVITY_MS: u64 = 5_000;
const ACTIVITY_KEEP_MS: i64 = 30_000;
const PACKAGE_MS: u64 = 60_000;
/// The member answers after its download of the package from here.
const UPDATE_START_MS: u64 = 75_000;
const SMALL_REPLY_BYTES: usize = 1024;
/// A member that can take a phone request now answered a poll in this time.
const READY_MS: i64 = 10_000;

/// The settings of a group. `new` has the values of the engine; tests change single members.
pub struct GroupOptions {
    /// `group.json`
    pub file: String,
    pub asb: AsbVersion,
    /// The name of local rows with no group: `asb_core::row::local_machine_name`.
    pub host_name: String,
    /// The name of this system in the package request.
    pub system: String,
    pub now: Clock,
    pub log: Box<dyn Fn(&str)>,
    pub address_ok: AddressOk,
    /// The state of a member, the merged rows, or the group changed.
    pub on_change: Box<dyn Fn()>,
    pub client: Rc<dyn MemberClient>,
    pub updater: Option<Rc<dyn GroupUpdater>>,
    pub timers: Rc<dyn Timers>,
}

impl GroupOptions {
    pub fn new(file: &str, asb: AsbVersion, host_name: &str) -> Self {
        Self {
            file: file.to_owned(),
            asb,
            host_name: host_name.to_owned(),
            system: system_name(),
            now: Arc::new(js::now_ms),
            log: Box::new(log_error),
            address_ok: valid_peer_address,
            on_change: Box::new(|| {}),
            client: Rc::new(NetworkClient::default()),
            updater: None,
            timers: Rc::new(SystemTimers),
        }
    }
}

/// An error of a join or an update. Its text can be the cut text of another machine, which can end with half an emoji.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupError {
    /// 500: the error has no text for the user.
    pub status_code: u16,
    pub message: Units,
    /// Another name, for a join with a refused one.
    pub suggestion: Option<String>,
}

impl From<HttpError> for GroupError {
    fn from(error: HttpError) -> Self {
        Self { status_code: error.status_code, message: (&*error.message).into(), suggestion: None }
    }
}

/// The join link of this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invitation {
    pub link: String,
    pub fingerprint: String,
    pub expires_at_ms: i64,
}

impl Invitation {
    pub fn to_json(&self) -> Lossless {
        json!({ "link": self.link, "fingerprint": self.fingerprint, "expiresAtMs": self.expires_at_ms }).into()
    }
}

/// `GET /api/group`
#[derive(Clone, Debug, PartialEq)]
pub struct GroupStatus {
    pub members: Vec<GroupMember>,
    /// The JSON object of the reply, without the state of the relay.
    pub json: Lossless,
}

/// The update of another member that runs.
struct RunningUpdate {
    /// The build before the update. `None` while the version of the member is not known.
    build: Option<String>,
    at_ms: i64,
    is_accepted: Cell<bool>,
}

struct MemberPoller {
    poller: Poller,
    /// The network of the saved entry that the poller has, as JSON text.
    saved: String,
}

/// The last activity reply of a member for a period (contract 4), kept 30 s; an offline member keeps its last reply.
#[derive(Default)]
struct KeptActivity {
    checked_at_ms: Option<i64>,
    is_online: bool,
    reply: Option<ActivityReply>,
    last_report_at_ms: i64,
    pending: Option<Shared<()>>,
}

/// The rows before the merge, for the replies to the members.
struct Exported {
    data: LocalExport,
    local_rows: Vec<Row>,
    /// The reply with no requests and no message states, and the flags that it has.
    cached: RefCell<Option<(Lossless, ExportBody)>>,
}

#[derive(Default)]
struct State {
    group: Option<Rc<Group>>,
    invite: Option<Invite>,
    exported: Option<Rc<Exported>>,
    is_started: bool,
    settings: GroupSettings,
    versions: MemberVersions,
    auto_update_runs: bool,
    member_updates: HashMap<String, Rc<RunningUpdate>>,
    /// By machine ID, in the order of the members when they came.
    pollers: OrderedMap<String, MemberPoller>,
    activity: HashMap<(String, Period), Rc<RefCell<KeptActivity>>>,
}

struct Inner {
    options: GroupOptions,
    gateway: OnceCell<Rc<dyn GroupGateway>>,
    server: OnceCell<Rc<dyn GroupServer>>,
    relay: OnceCell<Rc<dyn RelayRoutes>>,
    tls: RefCell<Option<GroupTls>>,
    queue: Rc<Mutex<()>>,
    state: RefCell<State>,
}

/// The machine group. A copy is the same group. It needs a `LocalSet`.
#[derive(Clone)]
pub struct MachineGroup(Rc<Inner>);

fn refuse(message: impl Into<String>) -> HttpError {
    HttpError::new(409, message)
}

/// An error with no status of its own: the caller shows a fixed text for it.
fn internal(error: impl std::fmt::Display) -> HttpError {
    HttpError::new(500, error.to_string())
}

fn error_reply(status: u16, error: &str) -> PeerReply {
    PeerReply { status, body: object([("error", text(error))]) }
}

/// The refusal of another machine: the first 200 units of the text that it gives with a 409.
fn refusal_of(reply: &ClientReply) -> Option<GroupError> {
    match reply.body.get("error") {
        Some(Lossless::String(error)) if reply.status == 409 => {
            Some(GroupError { status_code: 409, message: error.slice(0, Some(200)), suggestion: None })
        }
        _ => None,
    }
}

fn listening_json(listening: &[Address]) -> Lossless {
    let address = |item: &Address| object([("kind", text(&item.kind)), ("address", text(&item.address))]);
    Lossless::Array(listening.iter().map(address).collect())
}

impl MachineGroup {
    pub fn new(options: GroupOptions) -> Self {
        Self(Rc::new(Inner {
            options,
            gateway: OnceCell::new(),
            server: OnceCell::new(),
            relay: OnceCell::new(),
            tls: RefCell::default(),
            queue: Rc::default(),
            state: RefCell::default(),
        }))
    }

    /// The gateway needs the group first, so it comes later, but before each other call. Only the first one counts.
    pub fn set_gateway(&self, gateway: Rc<dyn GroupGateway>) {
        let _ = self.0.gateway.set(gateway);
    }

    pub fn set_server(&self, server: Rc<dyn GroupServer>) {
        let _ = self.0.server.set(server);
    }

    pub fn set_relay(&self, relay: Rc<dyn RelayRoutes>) {
        let _ = self.0.relay.set(relay);
    }

    fn options(&self) -> &GroupOptions {
        &self.0.options
    }

    fn gateway(&self) -> Result<&Rc<dyn GroupGateway>, HttpError> {
        self.0.gateway.get().ok_or_else(|| internal("The machine group has no gateway."))
    }

    fn server(&self) -> Option<&Rc<dyn GroupServer>> {
        self.0.server.get()
    }

    fn state(&self) -> Ref<'_, State> {
        self.0.state.borrow()
    }

    fn state_mut(&self) -> RefMut<'_, State> {
        self.0.state.borrow_mut()
    }

    fn group_now(&self) -> Option<Rc<Group>> {
        self.state().group.clone()
    }

    fn now(&self) -> i64 {
        (self.options().now)()
    }

    fn log(&self, line: &str) {
        (self.options().log)(line);
    }

    fn poller(&self, machine_id: &str) -> Option<Poller> {
        self.state().pollers.get(machine_id).map(|item| item.poller.clone())
    }

    /// The pollers of the members in their order; `Poller::state` has what the last polls gave (`peerStates`).
    pub fn pollers(&self) -> Vec<Poller> {
        self.state().pollers.ordered().into_iter().map(|(_, item)| item.poller.clone()).collect()
    }

    /// `serialize(action)`: runs the step after all steps before it, also when the caller goes away. An error of one step does not stop the next.
    fn queued<F>(&self, step: F) -> impl Future<Output = F::Output> + use<F>
    where
        F: Future<Output: 'static> + 'static,
    {
        let queue = self.0.queue.clone();
        let (sender, receiver) = oneshot::channel();
        let task = spawn_local(async move {
            let _turn = queue.lock().await;
            // Before the end of the turn: as in Node.js, the caller goes on before the next step.
            let _ = sender.send(step.await);
        });
        async {
            match receiver.await {
                Ok(result) => result,
                Err(_) => std::panic::resume_unwind(task.await.expect_err("a step with no result").into_panic()),
            }
        }
    }

    /// The certificate of this machine for the requests to the members. The gateway gives it one time.
    pub async fn tls(&self) -> Result<GroupTls, HttpError> {
        if let Some(tls) = &*self.0.tls.borrow() {
            return Ok(tls.clone());
        }
        let tls = self.gateway()?.credentials().await?;
        self.0.tls.replace(Some(tls.clone()));
        Ok(tls)
    }

    /// The addresses and the port with a listener.
    async fn network(&self) -> Result<(Lossless, u16), HttpError> {
        let network = self.gateway()?.network().await?;
        if !network.is_running && network.listening.is_empty() {
            return Err(refuse(NETWORK_OFF));
        }
        Ok((listening_json(&network.listening), network.port))
    }

    /// Each hello tells the member the current network of this machine, so a member that cannot reach the old one learns the new one.
    async fn hello_query(&self) -> String {
        match self.network().await {
            Ok((addresses, port)) if port >= 1024 && valid_addresses(Some(&addresses), self.options().address_ok) => {
                format!("?a={}&p={port}", encode_component(&join_addresses(&addresses)))
            }
            _ => String::new(),
        }
    }

    // The updates.

    /// The update of a member runs until its hello shows another build or a failed update, or 10 min pass. In the middle it goes offline.
    fn member_update(&self, member: &PeerMember) -> UpdateStatus {
        let hello = member.update.clone();
        let now_ms = self.now();
        let updates = &mut self.state_mut().member_updates;
        let Some(running) = updates.get(&member.machine_id) else {
            if hello.is_running() {
                let running = RunningUpdate { build: member.build(), at_ms: now_ms, is_accepted: true.into() };
                updates.insert(member.machine_id.clone(), Rc::new(running));
            }
            return hello;
        };
        let has_failed = running.is_accepted.get() && hello.state == UpdateState::Failed;
        if member.build() != running.build || has_failed {
            updates.remove(&member.machine_id);
            return hello;
        }
        if now_ms - running.at_ms < UPDATE_MS { UpdateStatus::running() } else { UpdateStatus::not_finished() }
    }

    fn remember_versions(&self) {
        let group = self.clone();
        let step = async move {
            if !group.state().is_started {
                return Ok(());
            }
            let pollers = group.pollers();
            let version = |poller: &Poller| {
                let state = poller.state();
                (state.member.machine_id.clone(), state.member.known_version())
            };
            let next: MemberVersions =
                pollers.iter().map(version).filter(|(_, version)| !version.version.is_empty()).collect();
            if next == group.state().versions {
                return Ok(());
            }
            let (file, saved) = (group.options().file.clone(), next.clone());
            blocking(move || save_member_versions(&file, &saved)).await?;
            group.state_mut().versions = next;
            Ok::<_, std::io::Error>(())
        };
        let (group, saved) = (self.clone(), self.queued(step));
        spawn_local(async move {
            if saved.await.is_err() {
                group.log("ASB cannot save the versions of the other machines.");
            }
        });
    }

    /// The online member with the newest ASB that is newer than this one.
    fn newest_online(&self) -> Option<Poller> {
        let is_newer = |poller: &Poller| {
            let state = poller.state();
            state.is_online && newer_asb(&state.member.known_version(), &self.options().asb)
        };
        self.pollers().into_iter().filter(is_newer).reduce(|best, next| {
            let is_better = newer_asb(&next.state().member.known_version(), &best.state().member.known_version());
            if is_better { next } else { best }
        })
    }

    /// Installs the ASB of this member here. A member that has no files for this system says so with a 409, and the next online member with the same
    /// version gets the request.
    async fn pull(
        &self,
        updater: &Rc<dyn GroupUpdater>,
        member: Poller,
        on_package: impl Future<Output = Result<(), HttpError>> + 'static,
    ) -> Result<(), GroupError> {
        let group = self.clone();
        let fetch = async move {
            // A member whose version is not known is not equal to one whose hello had no valid version.
            let version_of =
                |poller: &Poller| poller.state().member.version.clone().map(|known| (known.version, known.build));
            let version = version_of(&member);
            let is_other =
                |other: &Poller| !other.is(&member) && other.state().is_online && version_of(other) == version;
            let others: Vec<Poller> = group.pollers().into_iter().filter(is_other).collect();
            let path = format!("/peer/v1/package?system={}", group.options().system);
            let mut refused = GroupError::from(refuse(""));
            for member in std::iter::once(member).chain(others) {
                let failed = format!("ASB cannot get the new version from {}.", member.state().member.name);
                let reply = async {
                    let tls = group.tls().await?;
                    let call = member.state().call(&path, tls);
                    let limits =
                        PeerCall { timeout: Duration::from_millis(PACKAGE_MS), max_bytes: MAX_PACKAGE_BYTES, ..call };
                    group.options().client.request(limits).await.map_err(internal)
                };
                let reply = reply.await.map_err(|_| refuse(&*failed))?;
                if reply.status == 200 {
                    on_package.await?;
                    return Ok(reply.body);
                }
                refused = refusal_of(&reply).unwrap_or_else(|| refuse(failed).into());
                if reply.status != 409 {
                    break;
                }
            }
            Err(refused)
        };
        updater.start(Box::pin(fetch)).await
    }

    /// Runs after each member hello. It installs each build one time, and waits while a phone question or approval is open or a hidden wake process
    /// runs. A failed download does not count: the next hello tries it again.
    fn auto_update(&self) {
        let updater = self.options().updater.clone().filter(|updater| updater.refusal().is_empty());
        let Some(updater) = updater.filter(|_| self.state().settings.auto_update() && !self.state().auto_update_runs)
        else {
            return;
        };
        let Some(member) = self.newest_online() else { return };
        let build = member.state().member.build().unwrap_or_default();
        let is_busy = self.server().is_some_and(|server| server.has_open_phone_requests() || server.has_running_wake());
        if build.is_empty() || is_busy {
            return;
        }
        self.state_mut().auto_update_runs = true;
        let group = self.clone();
        spawn_local(async move {
            if let Err(error) = group.install(&updater, member, build).await {
                group.log(&format!("ASB cannot update itself: {}", error.message.to_string_lossy()));
            }
            group.state_mut().auto_update_runs = false;
        });
    }

    async fn install(&self, updater: &Rc<dyn GroupUpdater>, member: Poller, build: String) -> Result<(), GroupError> {
        if updater.state().await.is_running() || updater.tried(&build).await {
            return Ok(());
        }
        self.log(&format!("ASB gets a newer version from {}.", member.state().member.name));
        let mark = {
            let updater = updater.clone();
            async move { updater.mark_tried(&build).await }
        };
        self.pull(updater, member, mark).await
    }

    // The pollers and the file.

    /// One poller for each other member of the group: stops the ones of members that left, and starts the ones of new members.
    fn sync_pollers(&self) {
        let group = self.group_now().filter(|_| self.state().is_started);
        let own_id = group.as_ref().and_then(|group| group.own.as_ref()).map(|own| own.machine_id.clone());
        let active = group.iter().flat_map(|group| group.active_members());
        let is_other = |member: &&Arc<Member>| Some(&member.machine_id) != own_id.as_ref();
        let wanted: Vec<Arc<Member>> = active.filter(is_other).cloned().collect();
        let mut stopped = Vec::new();
        self.state_mut().pollers.retain(|machine_id, MemberPoller { poller, saved }| {
            let fingerprint = poller.state().member.fingerprint.clone();
            let member =
                wanted.iter().find(|member| member.machine_id == *machine_id && member.fingerprint == fingerprint);
            let Some(member) = member else {
                stopped.push(poller.clone());
                return false;
            };
            let state = &mut poller.state_mut().member;
            state.name.clone_from(&member.name);
            // Only a changed saved entry replaces the addresses and port that the poller learned from a hello reply.
            let network = member.saved_network();
            if *saved != network {
                (state.addresses, state.port) = (member.addresses().clone(), member.port);
            }
            *saved = network;
            true
        });
        stopped.iter().for_each(Poller::stop);
        for member in wanted {
            let machine_id = member.machine_id.clone();
            if self.state().pollers.contains(&machine_id) {
                continue;
            }
            let version =
                self.state().versions.iter().find(|(id, _)| *id == machine_id).map(|(_, version)| version.clone());
            let poller = self.new_poller(&member, version);
            let item = MemberPoller { poller: poller.clone(), saved: member.saved_network() };
            self.state_mut().pollers.get_or_insert_with(machine_id, || item);
            poller.start();
        }
        {
            let State { member_updates, pollers, .. } = &mut *self.state_mut();
            member_updates.retain(|machine_id, _| pollers.contains(machine_id));
        }
        self.remember_versions();
    }

    /// The callbacks hold the group weakly: a group that goes away ends its pollers.
    fn new_poller(&self, member: &Member, version: Option<AsbVersion>) -> Poller {
        let weak = Rc::downgrade(&self.0);
        let group = move || weak.upgrade().map(Self);
        let options = self.options();
        let machine_id = member.machine_id.clone();
        let tls = {
            let group = group.clone();
            move || -> LocalFuture<Result<GroupTls, HttpError>> {
                let group = group();
                Box::pin(async move {
                    match group {
                        Some(group) => group.tls().await,
                        None => Err(internal("The group ended.")),
                    }
                })
            }
        };
        let on_group = {
            let group = group.clone();
            move |value: Lossless| -> LocalFuture<()> {
                let Some(group) = group() else { return Box::pin(async {}) };
                let step = group.clone();
                let applied = group.queued(async move { step.apply_group(&value).await });
                // A failed save changes nothing; the next poll tries it again.
                Box::pin(async { drop(applied.await) })
            }
        };
        let on_change = {
            let group = group.clone();
            move || {
                if let Some(group) = group() {
                    (group.options().on_change)();
                }
            }
        };
        let on_removed = {
            let group = group.clone();
            move || {
                if let Some(group) = group() {
                    let step = group.clone();
                    drop(group.queued(async move { step.removed().await }));
                }
            }
        };
        let on_catch_up = {
            let group = group.clone();
            move || -> LocalFuture<()> {
                let Some(group) = group() else { return Box::pin(async {}) };
                group.remember_versions();
                group.auto_update();
                let pull = group.server().map(|server| server.board_pull(&machine_id));
                Box::pin(async {
                    if let Some(pull) = pull {
                        pull.await;
                    }
                })
            }
        };
        let hello_query = {
            let group = group.clone();
            move || -> LocalFuture<String> {
                let group = group();
                Box::pin(async move {
                    match group {
                        Some(group) => group.hello_query().await,
                        None => String::new(),
                    }
                })
            }
        };
        let hello_ms = move |member: &PeerMember| {
            let is_running = group().is_some_and(|group| group.member_update(member).is_running());
            if is_running { 5_000 } else { 60_000 }
        };
        Poller::new(PollerOptions {
            member: PeerMember::new(member, version),
            client: options.client.clone(),
            tls: Box::new(tls),
            address_ok: options.address_ok,
            on_group: Box::new(on_group),
            on_change: Box::new(on_change),
            on_removed: Box::new(on_removed),
            on_catch_up: Box::new(on_catch_up),
            hello_query: Box::new(hello_query),
            hello_ms: Box::new(hello_ms),
            now: options.now.clone(),
            timers: options.timers.clone(),
        })
    }

    async fn forget(&self) -> Result<(), HttpError> {
        let file = self.options().file.clone();
        blocking(move || asb_core::runtime_text::remove_file(file)).await.map_err(internal)?;
        {
            let mut state = self.state_mut();
            state.group = None;
            state.invite = None;
            state.exported = None;
        }
        self.sync_pollers();
        self.gateway()?.refresh_peer_listener().await?;
        (self.options().on_change)();
        Ok(())
    }

    /// Decision F: a tombstone for this machine, or a 410 from a member.
    async fn removed(&self) -> Result<(), HttpError> {
        if self.state().group.is_none() {
            return Ok(());
        }
        self.forget().await?;
        self.log("ASB: this machine was removed from the machine group.");
        Ok(())
    }

    /// Merges a group from a member; decision F: a tombstone for this machine makes it leave at once.
    async fn apply_group(&self, value: &Lossless) -> Result<(), HttpError> {
        let address_ok = self.options().address_ok;
        let Some(group) = self.group_now() else { return Ok(()) };
        let Some(remote) = Group::read(value, false, address_ok).map_err(internal)? else { return Ok(()) };
        let merged = group.merge(&remote);
        let fingerprint = self.tls().await?.fingerprint;
        if merged.own.as_ref().is_some_and(|own| merged.is_removed(&own.machine_id, &fingerprint)) {
            return self.removed().await;
        }
        let json = merged.to_json();
        if js::stringify_lossless(&json) == js::stringify_lossless(&group.to_json()) {
            return Ok(());
        }
        if !merged.is_valid(address_ok).map_err(internal)? {
            self.log("ASB did not apply a group update from another machine: the merged group is not valid.");
            return Ok(());
        }
        self.save(merged).await
    }

    async fn save(&self, next: Group) -> Result<(), HttpError> {
        let (file, json) = (self.options().file.clone(), next.to_json());
        blocking(move || save_group(&file, &json)).await.map_err(internal)?;
        self.state_mut().group = Some(Rc::new(next));
        self.sync_pollers();
        (self.options().on_change)();
        Ok(())
    }

    /// The entries of the phones of this machine that `has_phone` does not know.
    async fn phone_entries(
        &self,
        has_phone: impl Fn(&str) -> bool,
        added_by: &str,
    ) -> Result<Vec<Arc<Lossless>>, HttpError> {
        let devices = self.gateway()?.devices().await?;
        let new = devices.iter().filter(|device| !has_phone(&device.id));
        Ok(new.map(|device| phone_value(device, added_by, self.now())).collect())
    }

    // The status and the settings.

    /// `{ ...own, canUpdate, update }`
    async fn own_fields(&self) -> Vec<(&'static str, Lossless)> {
        let (can_update, update) = match &self.options().updater {
            Some(updater) => (updater.refusal().is_empty(), updater.state().await),
            None => (false, UpdateStatus::default()),
        };
        let mut fields = self.options().asb.fields().to_vec();
        fields.extend([("canUpdate", Lossless::Bool(can_update)), ("update", update.to_json())]);
        fields
    }

    async fn current_status(&self) -> Result<GroupStatus, HttpError> {
        let network = self.gateway()?.network().await?;
        let has_network = network.is_running || !network.listening.is_empty();
        let identity = if self.state().group.is_none() { self.gateway()?.identity().await } else { String::new() };
        let own = self.own_fields().await;
        let settings = self.state().settings.clone();
        let Some(group) = self.group_now() else {
            let name = suggest_name(&self.options().host_name, []);
            let own = [("machineId", text(&identity)), ("name", text(&name))].into_iter().chain(own);
            let json = object(
                [("groupId", text("")), ("self", object(own)), ("networkEnabled", Lossless::Bool(has_network))]
                    .into_iter()
                    .chain(settings.entries())
                    .chain([("members", Lossless::Array(Vec::new())), ("phones", Lossless::Array(Vec::new()))]),
            );
            return Ok(GroupStatus { members: Vec::new(), json });
        };
        let own_id = group.own.as_ref().map(|own| own.machine_id.clone()).unwrap_or_default();
        let (members, entries) = group.active_members().map(|member| self.member_status(member, &own_id, &own)).unzip();
        let phone = |phone: &Arc<Lossless>| {
            let field = |name| (name, phone.get(name).cloned().unwrap_or(Lossless::Null));
            object([field("deviceId"), field("name")])
        };
        let phones = group.active_phones().map(phone).collect();
        let own = group.own_fields().into_iter().chain(own.clone());
        let json = object(
            [
                ("groupId", text(&group.group_id)),
                ("self", object(own)),
                ("networkEnabled", Lossless::Bool(has_network)),
            ]
            .into_iter()
            .chain(settings.entries())
            .chain([("members", Lossless::Array(entries)), ("phones", Lossless::Array(phones))]),
        );
        Ok(GroupStatus { members, json })
    }

    fn member_status(
        &self,
        member: &Member,
        own_id: &str,
        own: &[(&'static str, Lossless)],
    ) -> (GroupMember, Lossless) {
        let is_self = member.machine_id == own_id;
        let state = self.poller(&member.machine_id).map(|poller| poller.state().clone());
        let is_online = is_self || state.as_ref().is_some_and(|state| state.is_online);
        let last_ok_at_ms = if is_self { self.now() } else { state.as_ref().map_or(0, |state| state.last_ok_at_ms) };
        let addresses = state.as_ref().map_or(member.addresses(), |state| &state.member.addresses);
        let mut fields = vec![
            ("machineId", text(&member.machine_id)),
            ("name", text(&member.name)),
            ("online", Lossless::Bool(is_online)),
            ("lastOkAtMs", Lossless::Number(last_ok_at_ms as f64)),
            ("addresses", addresses.clone()),
            ("isSelf", Lossless::Bool(is_self)),
        ];
        if is_self {
            fields.extend_from_slice(own);
        } else {
            let version = state.as_ref().map(|state| state.member.known_version()).unwrap_or_default();
            fields.extend(version.fields());
            let can_update = state.as_ref().is_some_and(|state| state.is_online && state.member.can_update);
            let update = state.map(|state| self.member_update(&state.member)).unwrap_or_default();
            fields.extend([("canUpdate", Lossless::Bool(can_update)), ("update", update.to_json())]);
        }
        let (machine_id, name) = (member.machine_id.clone(), member.name.clone());
        (GroupMember { machine_id, name, is_online, is_self }, object(fields))
    }

    pub async fn status(&self) -> Result<GroupStatus, HttpError> {
        let group = self.clone();
        self.queued(async move { group.current_status().await }).await
    }

    /// Loads the files and starts the pollers.
    pub async fn start(&self) -> Result<(), HttpError> {
        let group = self.clone();
        self.queued(async move {
            let (file, address_ok) = (group.options().file.clone(), group.options().address_ok);
            let path = file.clone();
            let loaded = blocking(move || load_group(&path, address_ok)).await.map_err(internal)?;
            let LoadedGroup { group: saved, warning } = loaded;
            if !warning.is_empty() {
                group.log(&format!("ASB: {warning}"));
            }
            group.state_mut().group = saved.map(Rc::new);
            let (settings, versions) =
                blocking(move || (GroupSettings::load(&file), load_member_versions(&file))).await;
            {
                let mut state = group.state_mut();
                (state.settings, state.versions, state.is_started) = (settings, versions, true);
            }
            if let Some(saved) = group.group_now() {
                let fingerprint = group.tls().await?.fingerprint;
                if saved.own.as_ref().is_some_and(|own| saved.is_removed(&own.machine_id, &fingerprint)) {
                    group.removed().await?;
                }
            }
            group.sync_pollers();
            if group.state().group.is_some() {
                group.gateway()?.refresh_peer_listener().await?;
            }
            Ok(())
        })
        .await
    }

    pub async fn stop(&self) {
        let group = self.clone();
        self.queued(async move {
            group.state_mut().is_started = false;
            group.sync_pollers();
        })
        .await;
    }

    /// Decision E: the name of local rows.
    pub fn self_name(&self) -> String {
        let name = self.own().map(|own| own.name);
        name.unwrap_or_else(|| self.options().host_name.clone())
    }

    /// This machine in the group, or `None` with no group.
    pub fn own(&self) -> Option<Own> {
        self.state().group.as_ref().and_then(|group| group.own.clone())
    }

    /// Preferences > Machines > `Sync pins and marks` and `Update ASB automatically`, and `asb group sync|auto-update on|off`: `change` has one or both keys.
    /// Turning the sync on pulls from the online members at once.
    pub async fn set_settings(&self, change: Vec<(String, bool)>) -> Result<GroupStatus, HttpError> {
        let group = self.clone();
        self.queued(async move {
            let file = group.options().file.clone();
            let next = blocking(move || {
                let next = GroupSettings::load(&file).with(change);
                next.save(&file).map(|()| next)
            });
            let next = next.await.map_err(internal)?;
            let resumes = next.board_sync() && !group.is_board_sync_on();
            group.state_mut().settings = next;
            if let Some(server) = group.server().filter(|_| resumes) {
                spawn_local(server.board_resume());
            }
            group.current_status().await
        })
        .await
    }

    /// The Update button and `asb group update`: this machine gets the newest version from a member now, or another member gets the version of this
    /// machine. It does not use the queue: a download can take a minute, and the status must still answer.
    pub async fn update(&self, machine_id: &str) -> Result<GroupStatus, GroupError> {
        let (group, machine_id) = (self.clone(), machine_id.to_owned());
        run_to_end(async move { group.start_update(&machine_id).await }).await
    }

    async fn start_update(&self, machine_id: &str) -> Result<GroupStatus, GroupError> {
        let (Some(own), Some(updater)) = (self.own(), self.options().updater.clone()) else {
            return Err(refuse(NO_GROUP).into());
        };
        if machine_id == own.machine_id {
            let refusal = updater.refusal();
            if !refusal.is_empty() {
                return Err(refuse(refusal).into());
            }
            if updater.state().await.is_running() {
                return Err(refuse(UPDATE_RUNS).into());
            }
            let newest = self.newest_online().ok_or_else(|| refuse(NEWEST))?;
            self.pull(&updater, newest, async { Ok(()) }).await?;
            return Ok(self.status().await?);
        }
        let poller = self.poller(machine_id).ok_or_else(|| refuse("No machine with this ID is in the group."))?;
        let state = poller.state().clone();
        let PeerMember { name, can_update, .. } = &state.member;
        if !state.is_online {
            return Err(refuse(format!("{name} is offline.")).into());
        }
        if self.member_update(&state.member).is_running() {
            return Err(refuse(UPDATE_RUNS).into());
        }
        if !can_update {
            return Err(refuse(format!("{name} cannot install an update from here.")).into());
        }
        if !newer_asb(&self.options().asb, &state.member.known_version()) {
            return Err(refuse(format!("{name} has this version or a newer one.")).into());
        }
        let running =
            Rc::new(RunningUpdate { build: state.member.build(), at_ms: self.now(), is_accepted: false.into() });
        self.state_mut().member_updates.insert(machine_id.to_owned(), running.clone());
        let reply = async {
            let call = state.call("/peer/v1/update", self.tls().await?).post(object([]));
            let call = PeerCall { timeout: Duration::from_millis(UPDATE_START_MS), ..call };
            self.options().client.request(call).await.map_err(internal)
        };
        let reply = reply.await.ok();
        let is_started = reply
            .as_ref()
            .is_some_and(|reply| reply.status == 200 && reply.body.get("started") == Some(&Lossless::Bool(true)));
        if !is_started {
            self.state_mut().member_updates.remove(machine_id);
            let refusal = reply.as_ref().and_then(refusal_of);
            // The member can have another name after the request.
            let name = &poller.state().member.name;
            return Err(refusal.unwrap_or_else(|| refuse(format!("{name} did not start the update.")).into()));
        }
        poller.state_mut().member.update = UpdateStatus::running();
        running.is_accepted.set(true);
        poller.reschedule_hello();
        Ok(self.status().await?)
    }

    /// For the tracker: the machine IDs of the active members. It is `None` before the group is loaded, so no record goes then, and an empty set when
    /// this machine is in no group, so the records and pins of the old members go.
    pub fn known_member_ids(&self) -> Option<HashSet<String>> {
        let state = self.state();
        let ids = |group: &Rc<Group>| group.active_members().map(|member| member.machine_id.clone()).collect();
        state.is_started.then(|| state.group.as_ref().map(ids).unwrap_or_default())
    }

    /// Adds the rows of the other members to a new board, in place. The export comes from the board before the merge, while it has only local rows
    /// (decision D).
    pub fn merge(&self, board: &mut Board) {
        let now_ms = self.now() as f64;
        let Some(own) = self.own() else {
            self.state_mut().exported = None;
            return;
        };
        let data = LocalExport::of(board, own.clone(), now_ms);
        let exported = Exported { data, local_rows: board.threads.clone(), cached: RefCell::default() };
        self.state_mut().exported = Some(Rc::new(exported));
        let pollers = self.pollers();
        let states: Vec<Ref<PollerState>> = pollers.iter().map(Poller::state).collect();
        let rows = states.iter().filter_map(|state| {
            Some(PeerRows {
                machine_id: &state.member.machine_id,
                name: &state.member.name,
                is_online: state.is_online,
                last_ok_at_ms: state.last_ok_at_ms as f64,
                sessions: state.sessions.as_deref()?,
            })
        });
        merge_peer_rows(board, &rows.collect::<Vec<_>>(), &own.machine_id, now_ms);
    }

    // The requests of the board and the phones for sessions of other machines.

    /// A phone that is paired with another member can take a request now. The pairings already sync in `group.json`. The poll lets a newer phone PC prove
    /// that it can take the request.
    pub fn member_phone_ready(&self, is_question: bool, was_seen: bool) -> bool {
        let Some(group) = self.group_now() else { return false };
        group.active_phones().any(|phone| {
            let Some(poller) = text_of(phone.get("addedBy")).and_then(|id| self.poller(&id)) else { return false };
            let state = poller.state();
            let answers = state.sessions.as_ref().and_then(|sessions| sessions.phone_answers);
            state.is_online
                && self.now() - state.last_ok_at_ms < READY_MS
                && answers
                    .is_some_and(|answers| (is_question || answers.can_approve) && (!was_seen || answers.is_recent))
        })
    }

    /// The state of the online member of a row, and the ID of the session there.
    fn online_member_of(&self, row: &Row) -> Option<(PollerState, String)> {
        let state = self.poller(row.text(key::MACHINE_ID))?.state().clone();
        let prefix = format!("m:{}:", state.member.machine_id).len();
        let thread_id = js::utf16_slice(row.text(key::ID), prefix.cast_signed(), None).into_owned();
        state.is_online.then_some((state, thread_id))
    }

    /// Sends the answer of a question or an approval to the machine of the row.
    pub async fn answer_member(&self, row: &Row, answer: Lossless, device: Option<PeerDevice>) -> PeerReply {
        const CLOSED: &str = "This question is closed.";
        /// The other machine says why it cannot type the answer, or that a newer request replaced this one.
        const SHOWN: [&str; 7] = [
            "Cannot answer in agy now. Answer on the PC.",
            "Cannot answer in MiniMax Code now. Answer on the PC.",
            "ASB typed the answer, but MiniMax Code still shows the request. Answer on the PC.",
            AGY_NO_FORM,
            REPLACED_ERROR,
            NATIVE_UNAVAILABLE,
            NATIVE_UNAVAILABLE_LINUX,
        ];
        let Some((state, thread_id)) = self.online_member_of(row) else { return error_reply(409, CLOSED) };
        // Contract P2b §1: the device goes only to a member that exports the flag; else the body stays exactly `{ threadId, answer }`.
        let takes_device = state.sessions.as_ref().and_then(|sessions| sessions.phone_messages);
        let device = device.filter(|_| takes_device.is_some_and(|flags| flags.takes_device));
        let body = [("threadId", text(&thread_id)), ("answer", answer)];
        let body = object(body.into_iter().chain(device.map(|device| ("device", device.to_json()))));
        let group = self.clone();
        let reply = run_to_end(async move {
            let call = state.call("/peer/v1/answer", group.tls().await?).post(body);
            let limits = PeerCall { timeout: Duration::from_millis(ANSWER_MS), max_bytes: SMALL_REPLY_BYTES, ..call };
            group.options().client.request(limits).await.map_err(internal)
        });
        match reply.await {
            Ok(reply) if reply.status == 200 && reply.body.get("answered") == Some(&Lossless::Bool(true)) => {
                PeerReply::new(200, json!({ "answered": true }))
            }
            Ok(reply) => match reply.status {
                400 => error_reply(400, "Invalid answer."),
                409 => {
                    let error = text_of(reply.body.get("error")).filter(|error| SHOWN.contains(&&**error));
                    error_reply(409, error.as_deref().unwrap_or(CLOSED))
                }
                404 | 410 => error_reply(409, CLOSED),
                _ => error_reply(503, "Cannot save the answer on the session machine."),
            },
            Err(_) => error_reply(503, "Cannot save the answer on the session machine."),
        }
    }

    /// Sends a message, with its files first, to the machine of the row. Only a text request of the board to a new member has a marker (contract P2b §3).
    pub async fn send_phone_message(
        &self,
        row: &Row,
        message_id: &str,
        message: Units,
        device: PeerDevice,
        files: Vec<ClaimedFile>,
        is_from_board: bool,
    ) -> PeerReply {
        let Some((state, thread_id)) = self.online_member_of(row) else { return error_reply(503, NOT_CONFIRMED) };
        let sessions = state.sessions.as_ref();
        let takes_files = sessions.is_some_and(|sessions| {
            sessions.phone_files && sessions.phone_messages.is_some_and(|flags| flags.takes_messages)
        });
        if !files.is_empty() && !takes_files {
            return error_reply(409, NOT_PHONE_ROW);
        }
        let body = vec![
            ("threadId", text(&thread_id)),
            ("messageId", text(message_id)),
            ("text", message.into()),
            ("device", device.to_json()),
        ];
        let group = self.clone();
        let sent = run_to_end(async move { group.send_with_files(&state, body, &device, files, is_from_board).await });
        sent.await.unwrap_or_else(|_| error_reply(503, NOT_CONFIRMED))
    }

    /// Each error is a send with an unknown end.
    async fn send_with_files(
        &self,
        state: &PollerState,
        mut body: Vec<(&'static str, Lossless)>,
        device: &PeerDevice,
        files: Vec<ClaimedFile>,
        is_from_board: bool,
    ) -> Result<PeerReply, HttpError> {
        let deadline = Instant::now() + Duration::from_millis(FILE_MESSAGE_MS);
        let left = || deadline.saturating_duration_since(Instant::now());
        let tls = self.tls().await?;
        let call = |path| PeerCall { method: "POST", max_bytes: SMALL_REPLY_BYTES, ..state.call(path, tls.clone()) };
        let send = async |call| self.options().client.request(call).await.map_err(internal);
        let mut uploaded: Vec<String> = Vec::new();
        for file in files {
            let name = encode_component(&file.name);
            let data = blocking(move || read_claimed_file(&file.path, file.size)).await;
            let Ok(Some(data)) = data else { return Ok(error_reply(400, FILE_MISSING)) };
            let reply = send(PeerCall {
                body: Some(PeerBody::File(data)),
                headers: vec![("x-asb-file-name", name), ("x-asb-phone-device-id", device.id.clone())],
                timeout: left(),
                ..call("/peer/v1/files")
            });
            let reply = reply.await?;
            if reply.status != 200 {
                return Ok(PeerReply { status: reply.status, body: reply.body });
            }
            let id = text_of(reply.body.get("fileId")).filter(|id| valid_file_id(id) && !uploaded.contains(id));
            uploaded.push(id.ok_or_else(|| internal("Invalid member file ID"))?);
        }
        let timeout = if uploaded.is_empty() { Duration::from_millis(MESSAGE_MS) } else { left() };
        if !uploaded.is_empty() {
            body.push(("files", Lossless::Array(uploaded.iter().map(|id| text(id)).collect())));
        } else if is_from_board {
            body.push(("board", Lossless::Bool(true)));
        }
        let reply = send(PeerCall { timeout, ..call("/peer/v1/message").post(object(body)) }).await?;
        Ok(PeerReply { status: reply.status, body: reply.body })
    }

    /// Contract 4, the asking side: the activity of each other active member, asked in parallel (5 s timeout each), by name.
    pub async fn activity(&self, period: Period) -> Vec<MemberReport> {
        // Members do not know the API-only 91d period: they answer it with all, and the asking side buckets the days.
        let period = if period == Period::Days91 { Period::All } else { period };
        let pollers = self.pollers();
        let ids: HashSet<String> = pollers.iter().map(|poller| poller.state().member.machine_id.clone()).collect();
        self.state_mut().activity.retain(|(machine_id, _), _| ids.contains(machine_id));
        let mut members = join_all(pollers.into_iter().map(|poller| self.member_activity(poller, period))).await;
        members.sort_by_cached_key(|member| (member.name.to_lowercase(), member.machine_id.clone()));
        members
    }

    async fn member_activity(&self, poller: Poller, period: Period) -> MemberReport {
        let key = (poller.state().member.machine_id.clone(), period);
        let entry = self.state_mut().activity.entry(key).or_default().clone();
        let is_due = {
            let entry = entry.borrow();
            entry.pending.is_none()
                && entry.checked_at_ms.is_none_or(|checked_at_ms| self.now() - checked_at_ms >= ACTIVITY_KEEP_MS)
        };
        if is_due {
            let (group, own, poller) = (self.clone(), entry.clone(), poller.clone());
            let read = Shared::spawn(async move {
                let reply = group.read_activity(&poller, period).await;
                let mut entry = own.borrow_mut();
                entry.is_online = reply.is_some();
                if let Some(reply) = reply {
                    entry.reply = Some(reply);
                    entry.last_report_at_ms = group.now();
                }
                entry.checked_at_ms = Some(group.now());
                entry.pending = None;
            });
            entry.borrow_mut().pending = Some(read);
        }
        let pending = entry.borrow().pending.clone();
        if let Some(pending) = pending {
            pending.wait().await;
        }
        let entry = entry.borrow();
        let state = poller.state();
        MemberReport {
            machine_id: state.member.machine_id.clone(),
            name: state.member.name.clone(),
            is_online: entry.is_online,
            last_report_at_ms: entry.last_report_at_ms,
            reply: entry.reply.clone(),
        }
    }

    async fn read_activity(&self, poller: &Poller, period: Period) -> Option<ActivityReply> {
        if !poller.state().is_online {
            return None;
        }
        let tls = self.tls().await.ok()?;
        let call = poller.state().call(&format!("/peer/v1/activity?period={}", period.name()), tls);
        let limits = PeerCall { timeout: Duration::from_millis(ACTIVITY_MS), max_bytes: MAX_ACTIVITY_BYTES, ..call };
        let reply = self.options().client.request(limits).await.ok()?;
        ActivityReply::read(&reply.body).filter(|_| reply.status == 200)
    }

    /// One request to an online member, with the request function and address of its poller; the state of the poller stays. `change` sets what is not the
    /// default of a GET.
    pub async fn fetch_from(
        &self,
        machine_id: &str,
        path: &str,
        change: impl FnOnce(PeerCall) -> PeerCall,
    ) -> Result<ClientReply, ClientError> {
        let failed = |message: &str| ClientError { code: String::new(), message: message.into(), handed_off: false };
        let poller = self.poller(machine_id).filter(|poller| poller.state().is_online);
        let poller = poller.ok_or_else(|| failed("offline"))?;
        let tls = self.tls().await.map_err(|error| failed(&error.message))?;
        let call = change(poller.state().call(path, tls));
        run_to_end(self.options().client.request(call)).await
    }

    fn has_chat_flag(&self, machine_id: &str, flag: fn(&MemberSessions) -> bool) -> bool {
        self.poller(machine_id).is_some_and(|poller| poller.state().sessions.as_deref().is_some_and(flag))
    }

    /// The member has older chat pages. Chat capabilities come from the last export of the member. An older member can omit them.
    pub fn chat_older(&self, machine_id: &str) -> bool {
        self.has_chat_flag(machine_id, |sessions| sessions.chat_older)
    }

    /// The chat of the member can have tool items.
    pub fn phone_tools(&self, machine_id: &str) -> bool {
        self.has_chat_flag(machine_id, |sessions| sessions.phone_tools)
    }

    // The members of the group.

    /// A join link for another machine. The first one makes the group.
    pub async fn invite(&self) -> Result<Invitation, HttpError> {
        let group = self.clone();
        self.queued(async move { group.make_invitation().await }).await
    }

    async fn make_invitation(&self) -> Result<Invitation, HttpError> {
        let address_ok = self.options().address_ok;
        let (addresses, port) = self.network().await?;
        let fingerprint = self.tls().await?.fingerprint;
        let next = match self.group_now() {
            None => {
                let name = suggest_name(&self.options().host_name, []);
                let own = Own { machine_id: machine_id_of(&fingerprint).to_owned(), name };
                let member = Member::new(&fingerprint, &own.name, addresses.clone(), port, &own.machine_id, self.now());
                let mut phones = self.phone_entries(|_| false, &own.machine_id).await?;
                phones.truncate(MAX_PHONES);
                let mut id = [0; 8];
                getrandom::fill(&mut id).expect("the system has a random source");
                let id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
                let next = Group::new(&id, own, member, phones);
                if !next.is_valid(address_ok).map_err(internal)? {
                    return Err(refuse("ASB cannot create a group with these network addresses."));
                }
                Some(next)
            }
            Some(group) => {
                // A machine that joins later polls this saved entry, so it must have the address and port of the join link.
                let own_id = group.own.as_ref().map(|own| own.machine_id.as_str()).unwrap_or_default();
                let place = group.members.iter().position(|member| member.machine_id == own_id);
                let place = place.ok_or_else(|| internal("This machine has no entry in the group."))?;
                let own = &group.members[place];
                if own.saved_network() == network_text(&addresses, port) {
                    None
                } else {
                    let mut next = (*group).clone();
                    next.members[place] = own.with_network(addresses.clone(), port);
                    if !next.is_valid(address_ok).map_err(internal)? {
                        return Err(refuse("ASB cannot save these network addresses in the group."));
                    }
                    Some(next)
                }
            }
        };
        if let Some(next) = next {
            self.save(next).await?;
        }
        let invite = Invite::new(self.now());
        self.state_mut().invite = Some(invite.clone());
        let group = self.group_now().ok_or_else(|| internal(NO_GROUP))?;
        let link = JoinLink {
            group_id: group.group_id.clone(),
            addresses,
            port,
            fingerprint: fingerprint.clone(),
            code: invite.code,
            name: group.own.as_ref().map(|own| own.name.clone()).unwrap_or_default(),
        };
        Ok(Invitation { link: link.build(), fingerprint, expires_at_ms: invite.expires_at_ms })
    }

    /// Joins the group of a join link. The result is the ID of the group. An empty name gives the host name.
    pub async fn join_group(&self, link: &str, name: &str) -> Result<String, GroupError> {
        let (group, link, name) = (self.clone(), link.to_owned(), name.to_owned());
        self.queued(async move { group.ask_to_join(&link, name).await }).await
    }

    async fn ask_to_join(&self, link: &str, name: String) -> Result<String, GroupError> {
        let address_ok = self.options().address_ok;
        let Some(link) = JoinLink::parse(link, address_ok) else {
            return Err(HttpError::new(400, "This join link is not valid.").into());
        };
        if self.state().group.is_some() {
            return Err(refuse("Leave the current group first.").into());
        }
        let (addresses, port) = self.network().await?;
        let own = self.tls().await?;
        if own.fingerprint == link.fingerprint {
            return Err(refuse("This link is from this machine.").into());
        }
        let wanted = if name.is_empty() { suggest_name(&self.options().host_name, []) } else { name };
        let body = object([
            ("code", text(&link.code)),
            ("name", text(&wanted)),
            ("addresses", addresses),
            ("port", Lossless::Number(port.into())),
        ]);
        let call =
            PeerCall::new(address_list(&link.addresses), link.port, &link.fingerprint, "/peer/v1/join", own.clone());
        let reply = self.options().client.request(call.post(body)).await;
        let reply = reply.map_err(|_| HttpError::new(502, "The other machine did not answer."))?;
        if let Some(refusal) = refusal_of(&reply) {
            let suggestion = text_of(reply.body.get("suggestion")).filter(|name| valid_name(name));
            return Err(GroupError { suggestion, ..refusal });
        }
        let refusal = match reply.status {
            401 => "The join code is not valid or has expired. Make a new invite on the other machine.",
            429 => "The other machine refused too many attempts. Wait one minute.",
            _ => "",
        };
        if !refusal.is_empty() {
            return Err(refuse(refusal).into());
        }
        let machine_id = machine_id_of(&own.fingerprint);
        let (joined, name) = joined_group(&reply, &link, &own.fingerprint, address_ok)?
            .ok_or_else(|| HttpError::new(502, "The other machine sent an invalid reply."))?;
        let mut next = joined.with_self(Own { machine_id: machine_id.to_owned(), name });
        let phones = self.phone_entries(|id| next.has_phone(id), machine_id).await?;
        next.phones.extend(phones);
        next.phones.truncate(MAX_PHONES);
        self.save(next).await?;
        Ok(link.group_id)
    }

    /// Takes another machine out of the group. Each member gets its tombstone with the group.
    pub async fn remove(&self, machine_id: &str) -> Result<GroupStatus, HttpError> {
        let (group, machine_id) = (self.clone(), machine_id.to_owned());
        self.queued(async move {
            let Some((saved, own)) = group.group_now().zip(group.own()) else { return Err(refuse(NO_GROUP)) };
            if machine_id == own.machine_id {
                return Err(refuse("Use asb group leave to leave the group."));
            }
            let member = saved.active_members().find(|member| member.machine_id == machine_id);
            let member = member.ok_or_else(|| HttpError::new(400, "No machine with this ID is in the group."))?;
            let tombstone = removed_value(&machine_id, &member.fingerprint, &own.machine_id, group.now());
            group.save(with_removed(&saved, tombstone)).await?;
            group.current_status().await
        })
        .await
    }

    /// Leaves the group, and tells one other member when one answers.
    pub async fn leave_group(&self) -> Result<(), HttpError> {
        let group = self.clone();
        self.queued(async move {
            if group.state().group.is_none() {
                return Err(refuse(NO_GROUP));
            }
            let own = group.tls().await?;
            let mut members = group.pollers();
            members.sort_by_key(|poller| !poller.state().is_online);
            // Best effort: the first member that answers in 4 s. Like in 1.26.0, a request that runs goes on after that time.
            let teller = group.clone();
            let told = spawn_local(async move {
                for member in members {
                    let mut call = member.state().call("/peer/v1/leave", own.clone()).post(object([]));
                    call.last_address.clear();
                    let reply = teller.options().client.request(call).await;
                    if reply.is_ok_and(|reply| reply.status == 200) {
                        return;
                    }
                }
            });
            let _ = tokio::time::timeout(Duration::from_millis(LEAVE_MS), told).await;
            group.forget().await
        })
        .await
    }

    /// A phone was paired with this machine.
    pub async fn phone_paired(&self, device: asb_core::machine_group::PairedPhone) {
        let group = self.clone();
        let step = async move {
            let Some((saved, own)) = group.group_now().zip(group.own()) else { return Ok(()) };
            if saved.has_phone(&device.id) || saved.active_phones().count() >= MAX_PHONES {
                return Ok(());
            }
            let mut next = (*saved).clone();
            next.phones.push(phone_value(&device, &own.machine_id, group.now()));
            group.save(next).await
        };
        self.log_failed_save(self.queued(step).await);
    }

    /// A phone of this machine was removed.
    pub async fn phone_revoked(&self, id: &str) {
        let (group, id) = (self.clone(), id.to_owned());
        let step = async move {
            let Some((saved, own)) = group.group_now().zip(group.own()) else { return Ok(()) };
            let mut change = saved.without_self();
            change.removed_phones.push(removed_phone_value(&id, &own.machine_id, group.now()));
            group.save(saved.merge(&change)).await
        };
        self.log_failed_save(self.queued(step).await);
    }

    fn log_failed_save(&self, result: Result<(), HttpError>) {
        if result.is_err() {
            self.log("ASB cannot save the machine group.");
        }
    }

    // The member routes.

    /// The current network of a member from the query of its hello, saved in its own active entry only.
    async fn keep_seen(&self, caller: &str, query: &[(String, String)]) -> Result<(), HttpError> {
        let address_ok = self.options().address_ok;
        let get = |name: &str| query.iter().find(|(key, _)| key == name).map(|(_, value)| value);
        let Some((group, own)) = self.group_now().zip(self.own()) else { return Ok(()) };
        let port = get("p").and_then(|port| port_of_text(port));
        let Some((addresses, port)) = get("a").map(|addresses| split_addresses(addresses)).zip(port) else {
            return Ok(());
        };
        let is_caller = |member: &&Arc<Member>| member.fingerprint == caller && member.machine_id != own.machine_id;
        let member = group.active_members().find(is_caller).cloned();
        let member = member.filter(|_| valid_addresses(Some(&addresses), address_ok));
        let Some(member) = member.filter(|member| member.saved_network() != network_text(&addresses, port)) else {
            return Ok(());
        };
        let mut next = (*group).clone();
        for item in &mut next.members {
            if Arc::ptr_eq(item, &member) {
                *item = member.with_network(addresses.clone(), port);
            }
        }
        if next.is_valid(address_ok).map_err(internal)? { self.save(next).await } else { Ok(()) }
    }

    /// The reply of the join route: the checks of the inviter.
    async fn admit(&self, value: &Lossless, caller: &str) -> Result<PeerReply, HttpError> {
        let saved = self.group_now().zip(self.own());
        let code = text_of(value.get("code")).unwrap_or_default();
        let now_ms = self.now();
        let has_code =
            saved.is_some() && self.state_mut().invite.as_mut().is_some_and(|invite| invite.check(&code, now_ms));
        let Some((group, own)) = saved.filter(|_| has_code) else {
            return Ok(error_reply(401, "This join code is not valid. Make a new invite."));
        };
        if group.removed.iter().any(|item| is_text(item, "certFingerprint", caller)) {
            return Ok(error_reply(409, "This machine was removed. Reset its identity and join again."));
        }
        let reply = |group: &Group| PeerReply {
            status: 200,
            body: object([("groupId", text(&group.group_id)), ("group", group.without_self().to_json())]),
        };
        let active: Vec<&Arc<Member>> = group.active_members().collect();
        // A member that asks again lost the reply of its join: it takes the group (and its saved name) from this reply.
        if active.iter().any(|member| member.fingerprint == caller) {
            self.state_mut().invite = None;
            return Ok(reply(&group));
        }
        let addresses = value.get("addresses").filter(|list| valid_addresses(Some(list), self.options().address_ok));
        let Some((addresses, port)) = addresses.zip(port_of(value.get("port"))) else {
            return Ok(error_reply(400, "Invalid join request."));
        };
        let name = text_of(value.get("name")).unwrap_or_default();
        let is_taken = active.iter().any(|member| member.name.eq_ignore_ascii_case(&name));
        if !valid_name(&name) || is_taken {
            let error = if valid_name(&name) {
                "Another machine in the group has this name."
            } else {
                "This machine name is not valid."
            };
            let wanted = value.get("name").map(Lossless::to_value).filter(js::truthy).unwrap_or_else(|| "".into());
            let wanted = js::try_string_of(&wanted).map_err(internal)?;
            let suggestion = suggest_name(&wanted, active.iter().map(|member| &*member.name));
            return Ok(PeerReply::new(409, json!({ "error": error, "suggestion": suggestion })));
        }
        if active.len() >= MAX_MEMBERS {
            return Ok(error_reply(409, "The group is full."));
        }
        let addresses = listening_json(&address_list(addresses));
        let member = Member::new(caller, &name, addresses, port, &own.machine_id, self.now());
        let mut next = (*group).clone();
        next.members.retain(|item| item.machine_id != member.machine_id);
        next.members.push(member);
        self.save(next.clone()).await?;
        self.state_mut().invite = None;
        Ok(reply(&next))
    }

    /// The session list for the other members.
    async fn export(&self, if_none_match: Option<String>) -> Result<TextReply, HttpError> {
        let server = self.server();
        if let Some(server) = server {
            server.dashboard(false).await?;
        }
        // A cached dashboard from before the group has no export.
        if let Some(server) = server.filter(|_| self.state().exported.is_none()) {
            server.dashboard(true).await?;
        }
        let was_seen = match server {
            Some(server) => server.phone_approval_recently_seen().await,
            None => false,
        };
        let Some(((group, own), exported)) = self.group_now().zip(self.own()).zip(self.state().exported.clone()) else {
            let body = js::stringify(&json!({ "error": "ASB has no session list yet." }));
            return Ok(TextReply { status: 503, etag: String::new(), body });
        };
        let gateway = self.gateway()?;
        let has_phone = group.active_phones().next().is_some();
        let (can_answer, can_approve) = (gateway.answer_ready(), gateway.approve_ready());
        let answers = can_answer && group.active_phones().any(|phone| is_text(phone, "addedBy", &own.machine_id));
        let answers = answers.then_some(PhoneAnswerFlags { can_approve, is_recent: can_approve && was_seen });
        // Contract P2b §0: this member's own switches and a paired phone in the group.
        let takes_messages = gateway.message_ready();
        let messages = has_phone.then(|| PhoneMessageFlags {
            takes_device: true,
            has_chat: gateway.send_text_ready(),
            takes_messages,
        });
        let has_files = takes_messages && has_phone && gateway.files_ready();
        let on = |name, is_on: bool| is_on.then_some((name, Lossless::Bool(true)));
        // The flags are part of the tag, so a switch change gives a new etag. The board and the tools need no phone switch.
        let flags = [
            answers.map(|flags| ("phoneAnswers", flags.to_json())),
            messages.map(|flags| ("phoneMessages", flags.to_json())),
            on("boardChat", true),
            on("phoneTools", true),
            on("phoneFiles", has_files),
            on("chatOlder", true),
        ];
        let flags = object(flags.into_iter().flatten());
        let more = self.open_row_fields(&exported.local_rows, can_answer && has_phone, can_approve);
        let current = if more.is_empty() {
            let mut cached = exported.cached.borrow_mut();
            match &*cached {
                Some((own, body)) if *own == flags => body.clone(),
                _ => {
                    let body = exported.data.body(&flags, |_| String::new());
                    cached.insert((flags, body)).1.clone()
                }
            }
        } else {
            exported.data.body(&flags, |id| more.get(id).cloned().unwrap_or_default())
        };
        let ExportBody { body, etag } = current;
        Ok(if if_none_match.as_deref() == Some(&*etag) {
            TextReply { status: 304, etag, body: String::new() }
        } else {
            TextReply { status: 200, etag, body }
        })
    }

    /// The fields that the export adds to a row at each reply, as JSON text by row ID: the open requests with the next-step card, and the state of the
    /// inbox. Open requests can change between two scans, so they are not in the cached export.
    fn open_row_fields(&self, rows: &[Row], can_answer: bool, can_approve: bool) -> HashMap<String, String> {
        let server = self.server().filter(|server| can_answer && server.has_open_phone_requests());
        // The baseline has maps by row ID, so the last one of two rows with one ID counts.
        let mut requests: HashMap<&str, Vec<Lossless>> = HashMap::new();
        let mut cards: HashMap<&str, &Lossless> = HashMap::new();
        let mut states: HashMap<&str, &Row> = HashMap::new();
        for row in rows {
            let id = row.text(key::ID);
            let is_open = |record: &Lossless| can_approve || is_text(record, "kind", "question");
            let is_local = ![key::REMOTE, key::REMOTE_CACHE, key::ARCHIVED].into_iter().any(|name| row.flag(name));
            if let Some(server) = server.filter(|_| is_local) {
                let records: Vec<Lossless> = server.open_requests(row).into_iter().filter(is_open).collect();
                if !records.is_empty() {
                    requests.insert(id, records);
                }
            }
            // A card whose session asks a real question stays out, as on the local list.
            if let Some(card) = row.hidden.next_step.as_ref().filter(|_| can_answer && !row.hidden.real_question) {
                cards.insert(id, card);
            }
            // Boards use the local reader and inbox state. Phone rights travel separately in `phoneMessages`.
            if has_member_chat(row) && (row.can_message().is_some() || row.flag(key::CHAT)) {
                states.insert(id, row);
            }
        }
        let ids: HashSet<&str> = requests.keys().chain(cards.keys()).chain(states.keys()).copied().collect();
        let fields_of = |id: &str| {
            let mut fields = Vec::new();
            // The first request (the approval when there are two, which an older phone PC shows), and the question as `phoneQuestion`.
            match (requests.get(id).map(Vec::as_slice), cards.get(id)) {
                (Some([first, rest @ ..]), _) => {
                    fields.push((key::PHONE_REQUEST, first.clone()));
                    fields.extend(rest.first().map(|second| (key::PHONE_QUESTION, second.clone())));
                }
                (_, Some(card)) => fields.push((key::PHONE_REQUEST, (*card).clone())),
                _ => {}
            }
            if let Some(row) = states.get(id) {
                fields.extend(row.can_message().map(|can_message| (key::CAN_MESSAGE, Lossless::Bool(can_message))));
                fields.extend(row.message_reason().map(|reason| (key::MESSAGE_REASON, text(reason))));
                if row.flag(key::CHAT) {
                    fields.push((key::CHAT, Lossless::Bool(true)));
                }
            }
            fields
        };
        let json = |id: &&str| {
            let json = js::stringify_lossless(&object(fields_of(id)));
            ((*id).to_owned(), format!(",{}", &json[1..json.len() - 1]))
        };
        ids.iter().map(json).collect()
    }

    /// The board or a phone of another machine reads the chat of a local row.
    async fn member_chat(&self, request: ChatRequest) -> Result<PeerReply, HttpError> {
        let ChatRequest { thread_id, tools, before, limit, board } = request;
        if thread_id.is_empty() || js::utf16_len(&thread_id) > 512 {
            return Ok(error_reply(404, "Thread not found"));
        }
        let has_paging = limit.is_some() || before.is_some();
        let is_allowed = board || self.gateway()?.send_text_ready();
        let chat = self.server().filter(|_| is_allowed);
        let chat = chat.and_then(|server| server.chat_member(MemberChat { thread_id, tools, before, limit }));
        let Some(chat) = chat else { return Ok(error_reply(404, NO_ROUTE)) };
        let mut reply = chat.await?;
        // Homes that know paging send a limit. A 1.20.0 home rejects an extra field in the reply.
        if let Lossless::Object(fields) = &mut reply.body
            && !has_paging
            && fields.get(&Units::from("older")).is_some_and(|older| js::truthy(&older.to_value()))
        {
            fields.shift_remove(&Units::from("older"));
        }
        Ok(reply)
    }

    async fn member_message(&self, value: Option<Lossless>, caller: &str) -> Result<PeerReply, HttpError> {
        const KEYS: [&str; 4] = ["threadId", "messageId", "text", "device"];
        let value = value.unwrap_or(Lossless::Null);
        let files = value.get("files").cloned();
        let is_from_board = value.get("board") == Some(&Lossless::Bool(true));
        let mut keys = KEYS.to_vec();
        if files.is_some() {
            keys.push("files");
        }
        if is_from_board {
            keys.push("board");
        }
        let thread_id = thread_id_of(&value).filter(|_| has_fields(&value, &keys));
        let device = value.get("device").and_then(PeerDevice::read);
        let Some((thread_id, device)) = thread_id.zip(device) else {
            return Ok(error_reply(400, "Invalid message."));
        };
        let is_allowed = is_from_board || self.gateway()?.message_ready();
        let message = MemberMessage {
            thread_id,
            message_id: value.get("messageId").cloned(),
            text: value.get("text").cloned(),
            file_device_id: files.is_some().then(|| format!("{caller}:{}", device.id)),
            files,
            device,
            is_from_board,
        };
        let sent = self.server().filter(|_| is_allowed).and_then(|server| server.message_member(message));
        match sent {
            Some(sent) => sent.await,
            None => Ok(error_reply(404, NO_ROUTE)),
        }
    }

    /// Contract P2b §1: `{ threadId, answer }` or `{ threadId, answer, device }`; a bad key or device is 400.
    async fn local_answer(&self, value: Lossless) -> Result<PeerReply, HttpError> {
        let given = value.get("device");
        let keys: &[&str] = if given.is_some() { &["threadId", "answer", "device"] } else { &["threadId", "answer"] };
        let thread_id = thread_id_of(&value).filter(|_| has_fields(&value, keys));
        let device = given.map(PeerDevice::read);
        let (Some(thread_id), None | Some(Some(_))) = (thread_id, &device) else {
            return Ok(error_reply(400, "Invalid answer."));
        };
        let answer = value.get("answer").cloned().unwrap_or(Lossless::Null);
        let answered =
            self.server().and_then(|server| server.answer_local_thread(&thread_id, answer, device.flatten()));
        match answered {
            Some(answered) => answered.await,
            None => Ok(error_reply(409, "This question is closed.")),
        }
    }

    /// Another member tells this machine to install the ASB of that member.
    async fn update_from(&self, caller: &str) -> PeerReply {
        let member = self.poller(machine_id_of(caller));
        let Some((updater, member)) = self.options().updater.clone().zip(member) else {
            return error_reply(404, NO_ROUTE);
        };
        match self.pull(&updater, member, async { Ok(()) }).await {
            Ok(()) => PeerReply::new(200, json!({ "started": true })),
            Err(error) if error.status_code == 500 => error_reply(409, "ASB cannot start the update."),
            Err(error) => PeerReply { status: 409, body: object([("error", error.message.into())]) },
        }
    }
}

/// `value.threadId` when it has 1 to 512 UTF-16 units.
fn thread_id_of(value: &Lossless) -> Option<String> {
    match value.get("threadId") {
        Some(Lossless::String(id)) if (1..=512).contains(&id.len()) => Some(id.to_string_lossy()),
        _ => None,
    }
}

/// The export gives the inbox state of this local row.
fn has_member_chat(row: &Row) -> bool {
    let has_chat = row.flag(key::CHAT);
    !row.flag(key::REMOTE)
        && match row.text(key::PROVIDER) {
            "claude-desktop-code" => match row.text(key::SURFACE) {
                "app" => true,
                "cli" => has_chat,
                _ => false,
            },
            "opencode" | "codex" | "antigravity" | "pi" | "mcode" => has_chat,
            _ => false,
        }
}

/// The group with one more tombstone of a machine.
fn with_removed(group: &Group, tombstone: Arc<Lossless>) -> Group {
    let mut change = group.without_self();
    change.removed.push(tombstone);
    group.merge(&change)
}

/// The group of a good join reply, and the name that this machine has in it. `None` for another reply.
fn joined_group(
    reply: &ClientReply,
    link: &JoinLink,
    own_fingerprint: &str,
    address_ok: AddressOk,
) -> Result<Option<(Group, String)>, HttpError> {
    let body = &reply.body;
    let own_id = machine_id_of(own_fingerprint);
    // Baseline bugs kept: these reads come before the check of the group, so three wrong forms of a reply stop the join with no text for the user.
    match body.get("group").and_then(|group| group.get("members")) {
        Some(Lossless::Array(members)) => {
            for member in members {
                if *member == Lossless::Null {
                    return Err(internal("Cannot read properties of null (reading 'machineId')"));
                }
                if is_text(member, "machineId", own_id) {
                    break;
                }
            }
        }
        Some(members) if !matches!(members.get("find"), None | Some(Lossless::Null)) => {
            return Err(internal("body?.group?.members?.find is not a function"));
        }
        _ => {}
    }
    let Some(group) = body.get("group").filter(|_| {
        reply.status == 200 && has_fields(body, &["groupId", "group"]) && is_text(body, "groupId", &link.group_id)
    }) else {
        return Ok(None);
    };
    if *group == Lossless::Null {
        return Err(internal("Cannot read properties of null (reading 'groupId')"));
    }
    if !is_text(group, "groupId", &link.group_id) {
        return Ok(None);
    }
    Ok(Group::read(group, false, address_ok).map_err(internal)?.and_then(|group| {
        let own = group.members.iter().find(|member| member.machine_id == own_id);
        let own = own.filter(|own| own.fingerprint == own_fingerprint)?;
        let has_inviter = group.active_members().any(|member| member.fingerprint == link.fingerprint);
        let name = own.name.clone();
        has_inviter.then_some((group, name))
    }))
}

impl SyncGroup for MachineGroup {
    fn self_id(&self) -> String {
        self.own().map(|own| own.machine_id).unwrap_or_default()
    }

    fn member_ids(&self) -> HashSet<String> {
        self.known_member_ids().unwrap_or_default()
    }

    fn is_board_sync_on(&self) -> bool {
        self.state().settings.board_sync()
    }

    fn online_members(&self) -> Vec<String> {
        let pollers = self.pollers();
        let online = pollers.iter().map(Poller::state).filter(|state| state.is_online);
        online.map(|state| state.member.machine_id.clone()).collect()
    }

    fn fetch_member(&self, machine_id: &str, path: &str, call: SyncCall) -> LocalFuture<Option<BoardReply>> {
        let (group, machine_id, path) = (self.clone(), machine_id.to_owned(), path.to_owned());
        Box::pin(async move {
            let change = |own: PeerCall| {
                let max_bytes = call.max_bytes.unwrap_or(own.max_bytes);
                let own = PeerCall { timeout: Duration::from_millis(call.timeout_ms), max_bytes, ..own };
                match call.body {
                    Some(body) => own.post(body),
                    None => own,
                }
            };
            let reply = group.fetch_from(&machine_id, &path, change).await.ok()?;
            Some(BoardReply { status: reply.status, body: reply.body })
        })
    }
}

type Answer<T> = LocalFuture<Result<T, HttpError>>;

impl MachineGroup {
    fn relay(&self) -> Result<&Rc<dyn RelayRoutes>, HttpError> {
        self.0.relay.get().ok_or_else(|| internal("The machine group has no relay."))
    }

    fn relay_reply(&self, ask: impl FnOnce(&dyn RelayRoutes) -> Reply) -> Reply {
        match self.relay() {
            Ok(relay) => ask(&**relay),
            Err(error) => Box::pin(async { Err(error) }),
        }
    }

    /// Runs a member route with its own copy of the group.
    fn answered<T: 'static, F>(&self, work: impl FnOnce(Self) -> F + 'static) -> Answer<T>
    where
        F: Future<Output = Result<T, HttpError>> + 'static,
    {
        run_to_end(work(self.clone()))
    }
}

/// The member routes of the gateway (plan 9.4). The checks of the certificate and the lists are synchronous: the gateway calls them in its queue.
impl PeerRoutes for MachineGroup {
    fn has(&self, route: OptionalRoute) -> bool {
        match route {
            OptionalRoute::Bridge | OptionalRoute::ResolveExact | OptionalRoute::DeliverExact => {
                self.relay().is_ok_and(|relay| relay.has(route))
            }
            _ => true,
        }
    }

    fn is_member(&self, caller: &str) -> bool {
        let group = self.group_now();
        group.is_some_and(|group| group.active_members().any(|member| member.fingerprint == caller))
    }

    fn is_removed(&self, caller: &str) -> bool {
        let group = self.group_now();
        group.is_some_and(|group| group.removed.iter().any(|item| is_text(item, "certFingerprint", caller)))
    }

    fn phones(&self) -> Vec<GroupPhone> {
        let Some(group) = self.group_now() else { return Vec::new() };
        let phone = |phone: &Arc<Lossless>| {
            let name = match phone.get("name") {
                Some(Lossless::String(name)) => name.clone(),
                _ => Units::from(""),
            };
            GroupPhone {
                // A list or a number is the hash of no token.
                token_hash: text_of(phone.get("tokenHash")).unwrap_or_default(),
                device_id: phone
                    .get("deviceId")
                    .map(|id| js::string_of(&id.to_value()).into_owned())
                    .unwrap_or_default(),
                name,
            }
        };
        group.active_phones().map(phone).collect()
    }

    /// The phone hello lists the members, so a phone can change to another engine (plan 15.1).
    fn engines(&self) -> Vec<GroupEngine> {
        let Some(group) = self.group_now() else { return Vec::new() };
        let engine = |member: &Arc<Member>| GroupEngine {
            machine_id: member.machine_id.clone(),
            name: member.name.clone(),
            port: member.port,
            fingerprint: member.fingerprint.clone(),
            addresses: match self.poller(&member.machine_id) {
                Some(poller) => poller.state().member.addresses.clone(),
                None => member.addresses().clone(),
            },
        };
        group.active_members().map(engine).collect()
    }

    fn seen(&self, caller: String, query: Vec<(String, String)>) -> LocalFuture<()> {
        let group = self.clone();
        let step = self.queued(async move { group.keep_seen(&caller, &query).await });
        // A failed save changes nothing.
        Box::pin(async { drop(step.await) })
    }

    fn hello(&self) -> Answer<Lossless> {
        self.answered(|group| async move {
            let network = group.gateway()?.network().await?;
            // Baseline bug kept: a group that went away while the hello waited gives a 500.
            let (saved, own) = group.group_now().zip(group.own()).ok_or_else(|| internal(NO_GROUP))?;
            let start = [
                ("api", Lossless::Number(1.0)),
                ("machineId", text(&own.machine_id)),
                ("name", text(&own.name)),
                ("groupId", text(&saved.group_id)),
            ];
            let end =
                [("addresses", listening_json(&network.listening)), ("port", Lossless::Number(network.port.into()))];
            Ok(object(start.into_iter().chain(group.own_fields().await).chain(end)))
        })
    }

    fn group(&self) -> Answer<Lossless> {
        let group = self.group_now().map(|group| group.without_self().to_json());
        Box::pin(async { group.ok_or_else(|| internal(NO_GROUP)) })
    }

    fn sessions(&self, if_none_match: Option<String>) -> Answer<TextReply> {
        self.answered(|group| async move { group.export(if_none_match).await })
    }

    fn peers(&self) -> Answer<PeerReply> {
        self.relay_reply(|relay| relay.peers())
    }

    fn join(&self, value: Lossless, caller: String) -> Answer<PeerReply> {
        let group = self.clone();
        Box::pin(self.queued(async move { group.admit(&value, &caller).await }))
    }

    fn leave(&self, caller: String) -> Answer<PeerReply> {
        let group = self.clone();
        Box::pin(self.queued(async move {
            let Some(saved) = group.group_now() else { return Ok(error_reply(401, NO_GROUP_MEMBER)) };
            let id = machine_id_of(&caller);
            group.save(with_removed(&saved, removed_value(id, &caller, id, group.now()))).await?;
            Ok(PeerReply::new(200, json!({ "left": true })))
        }))
    }

    fn deliver(&self, value: Option<Lossless>, caller: String) -> Answer<PeerReply> {
        self.relay_reply(|relay| relay.deliver(value, caller))
    }

    fn bridge(&self) -> Answer<PeerReply> {
        self.relay_reply(|relay| relay.bridge())
    }

    /// Contract 4: the local records of this machine only.
    fn activity(&self, period: Period) -> Answer<TextReply> {
        self.answered(move |group| async move {
            let body = match group.server() {
                Some(server) => server.activity_member(period).await?,
                None => None,
            };
            Ok(text_reply(body))
        })
    }

    /// Only the authenticated peer routes can mark a request as board traffic.
    fn chat(&self, request: ChatRequest) -> Answer<PeerReply> {
        self.answered(|group| async move { group.member_chat(request).await })
    }

    fn message(&self, value: Option<Lossless>, caller: String) -> Answer<PeerReply> {
        self.answered(|group| async move { group.member_message(value, &caller).await })
    }

    fn answer(&self, value: Lossless) -> Answer<PeerReply> {
        self.answered(|group| async move { group.local_answer(value).await })
    }

    /// `GET /peer/v1/package` and `POST /peer/v1/update`: a member gets the ASB of this machine, or tells this machine to get the ASB of the member.
    fn package(&self, query: Vec<(String, String)>) -> Answer<TextReply> {
        self.answered(|group| async move {
            match &group.options().updater {
                Some(updater) => updater.package(query).await,
                None => Ok(text_reply(None)),
            }
        })
    }

    fn update(&self, caller: String) -> Answer<PeerReply> {
        self.answered(|group| async move { Ok(group.update_from(&caller).await) })
    }

    fn resolve_exact(&self, value: Option<Lossless>, caller: String) -> Answer<PeerReply> {
        self.relay_reply(|relay| relay.resolve_exact(value, caller))
    }

    fn deliver_exact(&self, value: Option<Lossless>, caller: String) -> Answer<PeerReply> {
        self.relay_reply(|relay| relay.deliver_exact(value, caller))
    }

    /// `POST` and `GET /peer/v2/board`: the board sync of the server.
    fn board(&self, value: Option<Lossless>, caller: String) -> Answer<PeerReply> {
        self.answered(|group| async move {
            let value = value.unwrap_or(Lossless::Null);
            let pushed = group.server().and_then(|server| server.board_peer_push(value, machine_id_of(&caller)));
            Ok(board_reply(pushed).await)
        })
    }

    fn board_pull(&self, since_ms: i64, _caller: String) -> Answer<PeerReply> {
        self.answered(move |group| async move {
            Ok(board_reply(group.server().and_then(|server| server.board_peer_pull(since_ms))).await)
        })
    }
}

const NO_GROUP_MEMBER: &str = "This machine is not in the group.";

async fn board_reply(reply: Option<LocalFuture<BoardReply>>) -> PeerReply {
    let Some(reply) = reply else { return error_reply(404, NO_ROUTE) };
    let BoardReply { status, body } = reply.await;
    PeerReply { status, body }
}

/// `None`: there is no such route.
fn text_reply(body: Option<String>) -> TextReply {
    let status = if body.is_some() { 200 } else { 404 };
    let body = body.unwrap_or_else(|| js::stringify(&json!({ "error": NO_ROUTE })));
    TextReply { status, etag: String::new(), body }
}
