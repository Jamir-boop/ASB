//! The machine group (part 2G) with a made-up gateway, server, request function, clock, and timers: the ported tests, the comparison with 1.26.0
//! (`oracle.rs`), and two real groups on `127.0.0.1` (`two_machines.rs`). All data is made up.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::fs;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::machine_group::{
    AsbVersion, GroupSettings, PairedPhone, group_settings_path, load_group, valid_peer_address,
};
use asb_core::row::Row;
use asb_core::usage::buckets::Period;
use asb_engine::HttpError;
use asb_engine::board::Board;
use asb_engine::gateway::{PeerReply, PeerRoutes as _};
use asb_engine::group::*;
use asb_engine::http::{Address, ClientError, ClientReply};
use asb_engine::usage::LocalFuture;
use serde_json::{Value, json};
use tempfile::TempDir;

mod machine_group;
pub(crate) mod machine_peers;
mod members;
mod oracle;
mod steps;
#[cfg(unix)]
mod two_machines;
mod updates;

fn run<T>(test: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(test))
}

/// Lets the other tasks go on until they wait for a file, a timer, or a reply.
async fn settle() {
    for _ in 0..60 {
        tokio::task::yield_now().await;
    }
}

/// Waits for a state that another task changes. A file step needs real time.
async fn until(what: &str, is_there: impl Fn() -> bool) {
    for _ in 0..1000 {
        settle().await;
        if is_there() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{what}");
}

fn at(folder: &TempDir, part: &str) -> String {
    folder.path().join(part).to_str().unwrap().to_owned()
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("{value}"))
}

/// `base` with the fields of `extra`.
fn with(base: &Value, extra: Value) -> Value {
    let mut base = base.clone();
    base.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    base
}

/// `value` without these keys.
fn without(value: &Value, names: &[&str]) -> Value {
    let mut value = value.clone();
    value.as_object_mut().unwrap().retain(|name, _| !names.contains(&&**name));
    value
}

fn json_text(value: &Lossless) -> String {
    js::stringify_lossless(value)
}

/// The machine ID of the certificate with this letter.
pub(crate) fn id(letter: &str) -> String {
    letter.repeat(16)
}

pub(crate) fn pin(letter: &str) -> String {
    letter.repeat(64)
}

fn lan(address: &str) -> Value {
    json!({ "kind": "lan", "address": address })
}

fn member(letter: &str, name: &str) -> Value {
    json!({ "machineId": id(letter), "name": name, "certFingerprint": pin(letter), "addresses": [lan("192.168.1.10")], "port": 4630,
        "addedBy": id(letter), "addedAtMs": 10 })
}

fn tombstone(letter: &str, by: &str) -> Value {
    json!({ "machineId": id(letter), "certFingerprint": pin(letter), "removedBy": id(by), "removedAtMs": 20 })
}

/// The group of the machine `a` with these members.
fn group(members: Value, extra: Value) -> Value {
    let own = json!({ "machineId": id("a"), "name": members[0]["name"] });
    let base = json!({ "schema": 1, "groupId": "0123456789abcdef", "self": own, "members": members, "removed": [], "phones": [],
        "removedPhones": [] });
    with(&base, extra)
}

/// The timers of a test: they run only when the test says so.
pub(crate) struct TestTimers {
    clock: Arc<AtomicI64>,
    pending: Rc<RefCell<Vec<PendingTimer>>>,
    last: Cell<u64>,
}

struct PendingTimer {
    id: u64,
    ms: u64,
    at_ms: i64,
    run: Box<dyn FnOnce()>,
}

/// Takes the timer away when it goes away.
struct TimerHandle(u64, Rc<RefCell<Vec<PendingTimer>>>);

impl Drop for TimerHandle {
    fn drop(&mut self) {
        let mut pending = self.1.borrow_mut();
        let place = pending.iter().position(|timer| timer.id == self.0);
        let own = place.map(|place| pending.remove(place));
        drop(pending);
        drop(own);
    }
}

impl Timers for TestTimers {
    fn set(&self, delay_ms: u64, run: Box<dyn FnOnce()>) -> Box<dyn Any> {
        let id = self.last.get() + 1;
        self.last.set(id);
        let at_ms = self.clock.load(Ordering::Relaxed) + delay_ms.cast_signed();
        self.pending.borrow_mut().push(PendingTimer { id, ms: delay_ms, at_ms, run });
        Box::new(TimerHandle(id, self.pending.clone()))
    }
}

impl TestTimers {
    pub(crate) fn new(clock: &Arc<AtomicI64>) -> Rc<Self> {
        Rc::new(Self { clock: clock.clone(), pending: Rc::default(), last: Cell::default() })
    }

    pub(crate) fn delays(&self) -> Vec<u64> {
        self.pending.borrow().iter().map(|timer| timer.ms).collect()
    }

    /// Runs the newest timer, or the newest one with this delay.
    pub(crate) fn run(&self, ms: Option<u64>) {
        let timer = {
            let mut pending = self.pending.borrow_mut();
            let place = pending.iter().rposition(|timer| ms.is_none_or(|ms| timer.ms == ms));
            let place = place.unwrap_or_else(|| panic!("no timer of {ms:?} ms"));
            pending.remove(place)
        };
        (timer.run)();
    }

    async fn fire(&self, ms: u64) {
        self.run(Some(ms));
        settle().await;
    }

    async fn fire_newest(&self) {
        self.run(None);
        settle().await;
    }

    /// Runs each timer that waits now and is of one of these delays.
    pub(crate) async fn fire_all(&self, delays: &[u64]) {
        let due: Vec<PendingTimer> =
            self.pending.borrow_mut().extract_if(.., |timer| delays.contains(&timer.ms)).collect();
        for timer in due {
            (timer.run)();
        }
        settle().await;
    }
}

type Sent = LocalFuture<Result<ClientReply, ClientError>>;

/// A request function that keeps its calls.
pub(crate) struct TestClient {
    pub(crate) calls: RefCell<Vec<PeerCall>>,
    closed: RefCell<Vec<String>>,
    answer: RefCell<Rc<dyn Fn(PeerCall) -> Sent>>,
}

impl MemberClient for TestClient {
    fn request(&self, call: PeerCall) -> Sent {
        self.calls.borrow_mut().push(call.clone());
        let answer = self.answer.borrow().clone();
        answer(call)
    }

    fn close(&self, fingerprint: &str) {
        self.closed.borrow_mut().push(fingerprint.to_owned());
    }
}

pub(crate) fn down(code: &str) -> ClientError {
    ClientError { code: code.to_owned(), message: "down".to_owned(), handed_off: false }
}

pub(crate) fn reply(status: u16, body: impl Into<Lossless>) -> ClientReply {
    ClientReply { status, etag: String::new(), body: body.into(), address: String::new() }
}

impl TestClient {
    /// `None` is a request that fails.
    pub(crate) fn answers(&self, answer: impl Fn(&PeerCall) -> Option<ClientReply> + 'static) {
        self.answers_later(move |call| {
            let reply = answer(&call).ok_or_else(|| down("ECONNREFUSED"));
            Box::pin(async { reply })
        });
    }

    pub(crate) fn answers_later(&self, answer: impl Fn(PeerCall) -> Sent + 'static) {
        self.answer.replace(Rc::new(answer));
    }

    fn paths(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|call| call.path.clone()).collect()
    }

    /// The calls since the last look whose path starts with this text.
    fn take(&self, start: &str) -> Vec<PeerCall> {
        self.calls.take().into_iter().filter(|call| call.path.starts_with(start)).collect()
    }
}

impl Default for TestClient {
    fn default() -> Self {
        let answer = |_| -> Sent { Box::pin(async { Ok(reply(503, Value::Null)) }) };
        Self { calls: RefCell::default(), closed: RefCell::default(), answer: RefCell::new(Rc::new(answer)) }
    }
}

/// A gateway whose answers a test sets.
pub(crate) struct TestGateway {
    fingerprint: String,
    pub(crate) network: RefCell<Network>,
    pub(crate) devices: RefCell<Vec<PairedPhone>>,
    has_identity: Cell<bool>,
    pub(crate) can_answer: Cell<bool>,
    pub(crate) can_approve: Cell<bool>,
    pub(crate) can_send_text: Cell<bool>,
    pub(crate) can_message: Cell<bool>,
    pub(crate) has_files: Cell<bool>,
    refreshes: Cell<u32>,
}

fn addresses_of(list: &Value) -> Vec<Address> {
    let list = list.as_array().unwrap().iter();
    list.map(|item| Address { kind: str(&item["kind"]).into(), address: str(&item["address"]).into() }).collect()
}

impl TestGateway {
    pub(crate) fn new(letter: &str, address: &str) -> Self {
        Self {
            fingerprint: pin(letter),
            network: RefCell::new(Network {
                is_running: true,
                listening: addresses_of(&json!([lan(address)])),
                port: 4630,
            }),
            devices: RefCell::default(),
            has_identity: true.into(),
            can_answer: Cell::default(),
            can_approve: Cell::default(),
            can_send_text: Cell::default(),
            can_message: Cell::default(),
            has_files: Cell::default(),
            refreshes: Cell::default(),
        }
    }

    pub(crate) fn listens(&self, addresses: Value, port: u16) {
        let is_running = self.network.borrow().is_running;
        self.network.replace(Network { is_running, listening: addresses_of(&addresses), port });
    }
}

pub(crate) fn ready<T: 'static>(value: T) -> LocalFuture<T> {
    Box::pin(async { value })
}

impl GroupGateway for TestGateway {
    fn network(&self) -> LocalFuture<Result<Network, HttpError>> {
        ready(Ok(self.network.borrow().clone()))
    }

    fn credentials(&self) -> LocalFuture<Result<GroupTls, HttpError>> {
        ready(Ok(GroupTls { fingerprint: self.fingerprint.clone(), client: Err("no key".into()) }))
    }

    fn identity(&self) -> LocalFuture<String> {
        ready(if self.has_identity.get() { self.fingerprint[..16].to_owned() } else { String::new() })
    }

    fn devices(&self) -> LocalFuture<Result<Vec<PairedPhone>, HttpError>> {
        ready(Ok(self.devices.borrow().clone()))
    }

    fn refresh_peer_listener(&self) -> LocalFuture<Result<(), HttpError>> {
        self.refreshes.set(self.refreshes.get() + 1);
        ready(Ok(()))
    }

    fn answer_ready(&self) -> bool {
        self.can_answer.get()
    }

    fn approve_ready(&self) -> bool {
        self.can_approve.get()
    }

    fn send_text_ready(&self) -> bool {
        self.can_send_text.get()
    }

    fn message_ready(&self) -> bool {
        self.can_message.get()
    }

    fn files_ready(&self) -> bool {
        self.has_files.get()
    }
}

/// A machine with a made-up network, clock, and timers around its group.
struct World {
    _folder: TempDir,
    file: String,
    clock: Arc<AtomicI64>,
    timers: Rc<TestTimers>,
    client: Rc<TestClient>,
    gateway: Rc<TestGateway>,
    logs: Rc<RefCell<Vec<String>>>,
    changes: Rc<Cell<u32>>,
}

/// 2026-10-19T10:00:00Z
const NOW: i64 = 1_792_404_000_000;

impl World {
    fn new() -> Self {
        Self::of("a", "192.168.1.10")
    }

    fn of(letter: &str, address: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(NOW));
        Self {
            file: at(&folder, "group.json"),
            _folder: folder,
            timers: TestTimers::new(&clock),
            clock,
            client: Rc::default(),
            gateway: Rc::new(TestGateway::new(letter, address)),
            logs: Rc::default(),
            changes: Rc::default(),
        }
    }

    /// A world with this saved group.
    fn with_group(group: &Value) -> Self {
        let world = Self::new();
        world.save(group);
        world
    }

    fn save(&self, group: &Value) {
        fs::write(&self.file, format!("{}\n", js::stringify_pretty(group))).unwrap();
    }

    fn options(&self) -> GroupOptions {
        let (clock, logs, changes) = (self.clock.clone(), self.logs.clone(), self.changes.clone());
        GroupOptions {
            now: Arc::new(move || clock.load(Ordering::Relaxed)),
            log: Box::new(move |line| logs.borrow_mut().push(line.to_owned())),
            on_change: Box::new(move || changes.set(changes.get() + 1)),
            client: self.client.clone(),
            timers: self.timers.clone(),
            system: "linux-x64".into(),
            ..GroupOptions::new(&self.file, AsbVersion::default(), "pc")
        }
    }

    fn group_with(&self, change: impl FnOnce(&mut GroupOptions)) -> MachineGroup {
        let mut options = self.options();
        change(&mut options);
        let group = MachineGroup::new(options);
        group.set_gateway(self.gateway.clone());
        group
    }

    fn group(&self) -> MachineGroup {
        self.group_with(|_| ())
    }

    async fn started(&self) -> MachineGroup {
        let group = self.group();
        group.start().await.unwrap();
        settle().await;
        group
    }

    fn advance(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::Relaxed);
    }

    fn text(&self) -> String {
        fs::read_to_string(&self.file).unwrap()
    }

    fn saved(&self) -> Value {
        assert!(load_group(&self.file, valid_peer_address).unwrap().group.is_some(), "{}", self.text());
        js::parse(&self.text()).unwrap()
    }

    fn saved_member(&self, letter: &str) -> Value {
        let saved = self.saved();
        let members = saved["members"].as_array().unwrap();
        members.iter().find(|member| member["machineId"] == *id(letter)).unwrap().clone()
    }

    fn has_file(&self) -> bool {
        fs::exists(&self.file).unwrap()
    }
}

async fn status(group: &MachineGroup) -> Value {
    group.status().await.unwrap().json.to_value()
}

/// These fields of each member of the status.
fn of_members(status: &Value, names: &[&str]) -> Value {
    let fields = |member: &Value| names.iter().map(|name| member[*name].clone()).collect::<Value>();
    status["members"].as_array().unwrap().iter().map(fields).collect()
}

fn poller(group: &MachineGroup, letter: &str) -> Poller {
    let pollers = group.pollers().into_iter();
    pollers.into_iter().find(|poller| poller.state().member.machine_id == id(letter)).unwrap()
}

/// `JSON.stringify([addresses, port])` of the poller.
fn network_of(group: &MachineGroup, letter: &str) -> Value {
    let poller = poller(group, letter);
    let state = poller.state();
    json!([state.member.addresses.to_value(), state.member.port])
}

fn refused<T>(result: Result<T, impl Into<GroupError>>) -> (u16, String) {
    let error: GroupError = result.err().expect("an error").into();
    (error.status_code, error.message.to_string_lossy())
}

fn refusal(status: u16, message: &str) -> (u16, String) {
    (status, message.to_owned())
}

/// `[status, body]`
fn both(reply: Result<PeerReply, HttpError>) -> Value {
    let reply = reply.unwrap();
    json!([reply.status, reply.body.to_value()])
}

fn failure(status: u16, message: &str) -> Value {
    json!([status, { "error": message }])
}

/// A server with one board whose answers a test sets. It gives `200` to each call of a member and keeps the call.
struct TestServer {
    group: MachineGroup,
    board: RefCell<Rc<dyn Fn() -> Board>>,
    calls: RefCell<Vec<Value>>,
    /// The open requests of the row with this ID.
    requests: RefCell<Vec<(String, Lossless)>>,
    has_wake: Cell<bool>,
    was_seen: Cell<bool>,
    /// The next answer to an answer of a phone.
    refusal: RefCell<Option<&'static str>>,
}

impl TestServer {
    /// The server of this group from now on.
    fn of(group: &MachineGroup, board: impl Fn() -> Board + 'static) -> Rc<Self> {
        let server = Rc::new(Self {
            group: group.clone(),
            board: RefCell::new(Rc::new(board)),
            calls: RefCell::default(),
            requests: RefCell::default(),
            has_wake: Cell::default(),
            was_seen: Cell::default(),
            refusal: RefCell::default(),
        });
        group.set_server(server.clone());
        server
    }

    /// The merged list.
    fn scan(&self) -> Board {
        let mut board = (self.board.borrow().clone())();
        self.group.merge(&mut board);
        board
    }

    fn opens(&self, row_id: &str, request: Value) {
        self.requests.borrow_mut().push((row_id.to_owned(), request.into()));
    }

    fn call(&self, call: Value, done: &str) -> PeerReply {
        self.calls.borrow_mut().push(call);
        PeerReply::new(200, json!({ done: true }))
    }

    fn last_call(&self) -> Value {
        self.calls.borrow().last().cloned().unwrap_or_default()
    }
}

fn device_json(device: Option<PeerDevice>) -> Value {
    device.map(|device| device.to_json().to_value()).unwrap_or_default()
}

impl GroupServer for TestServer {
    fn dashboard(&self, _force: bool) -> LocalFuture<Result<(), HttpError>> {
        self.scan();
        ready(Ok(()))
    }

    fn phone_approval_recently_seen(&self) -> LocalFuture<bool> {
        ready(self.was_seen.get())
    }

    fn has_open_phone_requests(&self) -> bool {
        !self.requests.borrow().is_empty()
    }

    fn has_running_wake(&self) -> bool {
        self.has_wake.get()
    }

    fn open_requests(&self, row: &Row) -> Vec<Lossless> {
        let requests = self.requests.borrow();
        requests.iter().filter(|(id, _)| id == row.text("id")).map(|(_, request)| request.clone()).collect()
    }

    fn answer_local_thread(&self, thread_id: &str, answer: Lossless, device: Option<PeerDevice>) -> Option<Reply> {
        let reply = match self.refusal.take() {
            Some(refusal) => PeerReply::new(409, json!({ "error": refusal })),
            None => self.call(json!([thread_id, answer.to_value(), device_json(device)]), "answered"),
        };
        Some(ready(Ok(reply)))
    }

    fn chat_member(&self, chat: MemberChat) -> Option<Reply> {
        self.call(json!([chat.thread_id, chat.tools, chat.before, chat.limit]), "chat");
        let body = json!({ "api": 1, "threadId": chat.thread_id, "more": true, "turns": [], "older": "cursor" });
        Some(ready(Ok(PeerReply::new(200, body))))
    }

    fn message_member(&self, message: MemberMessage) -> Option<Reply> {
        let value = |value: Option<Lossless>| value.map(|value| value.to_value());
        let call = json!([
            message.thread_id,
            value(message.message_id),
            value(message.text),
            value(message.files),
            message.device.to_json().to_value(),
            message.file_device_id,
            message.is_from_board
        ]);
        Some(ready(Ok(self.call(call, "sent"))))
    }

    fn activity_member(&self, period: Period) -> LocalFuture<Result<Option<String>, HttpError>> {
        self.calls.borrow_mut().push(period.name().into());
        ready(Ok(Some(r#"{"messages":[],"usage":[],"scan":{"complete":true,"files":2,"scannedFiles":2}}"#.into())))
    }
}

fn link_values(link: &str) -> asb_core::machine_group::JoinLink {
    asb_core::machine_group::JoinLink::parse(link, valid_peer_address).unwrap_or_else(|| panic!("{link}"))
}
