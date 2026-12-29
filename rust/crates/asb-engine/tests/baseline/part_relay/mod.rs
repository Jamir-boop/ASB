//! The message relay and the machine update (part 2H): the ported tests, the comparison with 1.26.0 (`oracle.rs`), and one run with the real relay
//! program (`real_relay.rs`). All data is made up: the group, the members, the relay process, the binder, and the clock.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::path::join;
use asb_core::platform::{Env, Platform};
use asb_core::references::{ReferenceType, parse_reference};
use asb_core::safe_file::set_mode;
use asb_engine::HttpError;
use asb_engine::gateway::PeerReply;
use asb_engine::group::{GroupTls, MemberClient, PeerCall, PeerMember, PollerState, version::UpdateStatus};
use asb_engine::http::{ClientError, ClientReply};
use asb_engine::relay::*;
use asb_engine::targets::{Binding, Identity, ReturnTarget};
use asb_engine::usage::LocalFuture;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::spawn_local;

use crate::support::{at, env, short_folder};

mod links;
mod oracle;
mod programs;
mod real_relay;
mod relay_api;
mod supervisor;
mod update;

const A: &str = "aaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccc";
const ID: &str = "123e4567-e89b-12d3-a456-426614174000";
const ID2: &str = "123e4567-e89b-12d3-a456-426614174001";
const SCOPE_TAG: &str = "cccccccccccccccccccccccccccccccc";

/// The certificate of a member.
fn pin(machine_id: &str) -> String {
    machine_id.to_owned() + &"f".repeat(48)
}

fn token() -> String {
    "e".repeat(64)
}

fn first_line(port: u16) -> String {
    json!({ "port": port, "token": token() }).to_string()
}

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

/// Waits for a state that another task changes.
async fn until(what: &str, is_there: impl Fn() -> bool) {
    for _ in 0..1500 {
        settle().await;
        if is_there() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{what}");
}

fn ready<T: 'static>(value: T) -> LocalFuture<T> {
    Box::pin(async { value })
}

fn text_of(value: &Lossless) -> String {
    js::stringify_lossless(value)
}

fn read_json(text: &str) -> Lossless {
    js::read_lossless(text).unwrap_or_else(|error| panic!("{error}: {text}"))
}

/// `[status, body]`
fn both(reply: PeerReply) -> Value {
    json!([reply.status, reply.body.to_value()])
}

fn member(machine_id: &str, name: &str) -> PollerState {
    PollerState {
        member: PeerMember {
            machine_id: machine_id.into(),
            name: name.into(),
            fingerprint: pin(machine_id),
            addresses: json!([{ "kind": "lan", "address": "10.0.0.2" }]).into(),
            port: 4630,
            version: None,
            can_update: false,
            update: UpdateStatus::default(),
        },
        is_online: true,
        last_ok_at_ms: 0,
        sessions: None,
        error: String::new(),
        last_address: String::new(),
    }
}

fn members(ids: &[&str]) -> Vec<PollerState> {
    ids.iter().map(|id| member(id, if *id == B { "beta" } else { "gamma" })).collect()
}

#[derive(Default)]
struct TestGroup {
    own_id: Cell<&'static str>,
    members: RefCell<Vec<PollerState>>,
}

impl TestGroup {
    fn change(&self, index: usize, change: impl FnOnce(&mut PollerState)) {
        change(&mut self.members.borrow_mut()[index]);
    }
}

impl RelayGroup for TestGroup {
    fn self_id(&self) -> String {
        self.own_id.get().into()
    }

    fn self_name(&self) -> String {
        "alpha".into()
    }

    fn members(&self) -> Vec<PollerState> {
        self.members.borrow().clone()
    }

    fn tls(&self) -> LocalFuture<Result<GroupTls, HttpError>> {
        ready(Ok(GroupTls { fingerprint: "own".into(), client: Err("no key".into()) }))
    }
}

type Sent = LocalFuture<Result<ClientReply, ClientError>>;

/// A request function that keeps its calls.
struct TestClient {
    calls: RefCell<Vec<PeerCall>>,
    answer: RefCell<Rc<dyn Fn(PeerCall) -> Sent>>,
}

impl Default for TestClient {
    fn default() -> Self {
        Self { calls: RefCell::default(), answer: RefCell::new(Rc::new(|_| ready(Err(lost(false))))) }
    }
}

impl MemberClient for TestClient {
    fn request(&self, call: PeerCall) -> Sent {
        self.calls.borrow_mut().push(call.clone());
        let answer = self.answer.borrow().clone();
        answer(call)
    }

    fn close(&self, _fingerprint: &str) {}
}

/// A request with no answer.
fn lost(handed_off: bool) -> ClientError {
    ClientError { code: "timeout".into(), message: "timeout".into(), handed_off }
}

fn reply(status: u16, body: Value) -> Result<ClientReply, ClientError> {
    Ok(ClientReply { status, etag: String::new(), body: body.into(), address: "10.0.0.9".into() })
}

fn body_of(call: &PeerCall) -> Value {
    match &call.body {
        Some(asb_engine::group::PeerBody::Json(body)) => body.to_value(),
        _ => Value::Null,
    }
}

/// The member that a call goes to.
fn machine_of(call: &PeerCall) -> &str {
    &call.fingerprint[..16]
}

impl TestClient {
    fn answers(&self, answer: impl Fn(&PeerCall) -> Result<ClientReply, ClientError> + 'static) {
        self.answer.replace(Rc::new(move |call| ready(answer(&call))));
    }

    /// The calls since the last look without the reads of the peer lists.
    fn take(&self) -> Vec<PeerCall> {
        self.calls.take().into_iter().filter(|call| call.path != "/peer/v1/peers").collect()
    }

    fn take_paths(&self) -> Vec<String> {
        self.take().into_iter().map(|call| call.path).collect()
    }

    fn list_reads(&self) -> usize {
        self.calls.borrow().iter().filter(|call| call.path == "/peer/v1/peers").count()
    }
}

type Bind = Rc<dyn Fn(&BindRequest) -> Result<Binding, &'static str>>;

/// A binder that keeps its calls.
struct TestBinder {
    calls: RefCell<Vec<BindRequest>>,
    answer: RefCell<Bind>,
}

impl TestBinder {
    fn answers(&self, answer: impl Fn(&BindRequest) -> Result<Binding, &'static str> + 'static) {
        self.answer.replace(Rc::new(answer));
    }
}

impl Default for TestBinder {
    fn default() -> Self {
        Self { calls: RefCell::default(), answer: RefCell::new(Rc::new(|_| Err(""))) }
    }
}

impl TargetBinder for TestBinder {
    fn bind(&self, request: BindRequest) -> LocalFuture<Result<Binding, &'static str>> {
        let answer = self.answer.borrow().clone();
        let result = answer(&request);
        self.calls.borrow_mut().push(request);
        ready(result)
    }
}

fn binding(message_id: &str, expires_at_ms: i64) -> Binding {
    Binding {
        registry_home: "/synthetic/sessions".into(),
        runtime_session_id: ID.into(),
        pid: 5,
        proc_start: "50".into(),
        messaging_socket_path: "/synthetic/5.sock".into(),
        msg_id: Some(message_id.into()),
        host_session_id: None,
        expires_at_ms: expires_at_ms as f64,
    }
}

/// How a made-up relay process acts.
#[derive(Clone)]
struct ChildPlan {
    line: Option<String>,
    /// It ends by itself after its line.
    exit_code: Option<i32>,
    ignores_term: bool,
    ends_with_input: bool,
}

impl ChildPlan {
    fn line(line: impl Into<String>) -> Self {
        Self { line: Some(line.into()), exit_code: None, ignores_term: false, ends_with_input: false }
    }

    fn port(port: u16) -> Self {
        Self::line(first_line(port))
    }

    fn silent() -> Self {
        Self { line: None, ..Self::line("") }
    }
}

struct TestChild {
    plan: ChildPlan,
    program: String,
    args: Vec<String>,
    env: Env,
    signals: RefCell<Vec<EndSignal>>,
    has_input_ended: Cell<bool>,
    output: RefCell<Option<DuplexStream>>,
    exit: RefCell<Option<oneshot::Sender<Option<i32>>>>,
}

impl TestChild {
    fn finish(&self, code: Option<i32>) {
        self.output.take();
        if let Some(exit) = self.exit.take() {
            let _ = exit.send(code);
        }
    }
}

struct TestInput(Rc<TestChild>);

impl Drop for TestInput {
    fn drop(&mut self) {
        self.0.has_input_ended.set(true);
        if self.0.plan.ends_with_input {
            self.0.finish(Some(0));
        }
    }
}

fn start_child(command: &RelayCommand, plan: ChildPlan) -> (Rc<TestChild>, RelayProcess) {
    let (mut writer, output) = tokio::io::duplex(64 * 1024);
    let (exit, ended) = oneshot::channel();
    let child = Rc::new(TestChild {
        plan: plan.clone(),
        program: command.program.clone(),
        args: command.args.clone(),
        env: command.env.clone(),
        signals: RefCell::default(),
        has_input_ended: Cell::default(),
        output: RefCell::default(),
        exit: RefCell::new(Some(exit)),
    });
    let own = child.clone();
    spawn_local(async move {
        if let Some(line) = &plan.line {
            writer.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        }
        own.output.replace(Some(writer));
        if plan.exit_code.is_some() {
            settle().await;
            own.finish(plan.exit_code);
        }
    });
    let own = child.clone();
    let signal = move |signal| {
        own.signals.borrow_mut().push(signal);
        if !(signal == EndSignal::Term && own.plan.ignores_term) {
            let own = own.clone();
            spawn_local(async move { own.finish(None) });
        }
    };
    let process = RelayProcess {
        input: Box::new(TestInput(child.clone())),
        output: Box::new(output),
        exit: Box::pin(async { ended.await.unwrap_or_default() }),
        signal: Box::new(signal),
    };
    (child, process)
}

type Write = (Option<String>, String, String);

/// The machine `a` with a made-up group around its relay.
struct World {
    folder: TempDir,
    root: String,
    group: Rc<TestGroup>,
    client: Rc<TestClient>,
    binder: Rc<TestBinder>,
    clock: Arc<AtomicI64>,
    logs: Rc<RefCell<Vec<String>>>,
    children: Rc<RefCell<Vec<Rc<TestChild>>>>,
    for_answers: Rc<Cell<bool>>,
}

impl World {
    /// A root with the relay file, a PATH with `bun` and `cat`, and a runtime folder.
    fn new(ids: &[&str]) -> Self {
        let folder = short_folder();
        let root = folder.path().to_str().unwrap().to_owned();
        fs::create_dir_all(at(&folder, "bridge/dist")).unwrap();
        fs::create_dir(at(&folder, "bin")).unwrap();
        fs::write(at(&folder, "bridge/dist/relay.js"), "").unwrap();
        for name in ["bin/bun", "bin/cat"] {
            make_program(&at(&folder, name));
        }
        Self {
            folder,
            root,
            group: Rc::new(TestGroup { own_id: A.into(), members: members(ids).into() }),
            client: Rc::default(),
            binder: Rc::default(),
            clock: Arc::new(AtomicI64::new(1_000_000)),
            logs: Rc::default(),
            children: Rc::default(),
            for_answers: Rc::default(),
        }
    }

    fn at(&self, part: &str) -> String {
        at(&self.folder, part)
    }

    fn options(&self, plan: impl Fn(usize) -> ChildPlan + 'static) -> RelayOptions {
        let (clock, logs, children) = (self.clock.clone(), self.logs.clone(), self.children.clone());
        let engine =
            RelayEngine { port: 4659, source_token: "d".repeat(64), root: self.root.clone(), home: self.at("home") };
        let for_answers = self.for_answers.clone();
        let for_answers = Box::new(move || ready(for_answers.get()));
        let base = RelayOptions::new(
            engine,
            self.group.clone(),
            self.client.clone(),
            self.binder.clone(),
            Arc::default(),
            for_answers,
        );
        RelayOptions {
            platform: Platform::Linux,
            env: env(&[("PATH", &self.at("bin")), ("XDG_RUNTIME_DIR", &self.at("run"))]),
            cat_path: String::new(),
            now: Arc::new(move || clock.load(Ordering::Relaxed)),
            log: Box::new(move |line| logs.borrow_mut().push(line.to_owned())),
            first_line_ms: 200,
            stop_ms: 50,
            start: Box::new(move |command| {
                let index = children.borrow().len();
                let (child, process) = start_child(command, plan(index));
                children.borrow_mut().push(child);
                Ok(process)
            }),
            ..base
        }
    }

    fn relay(&self, plan: impl Fn(usize) -> ChildPlan + 'static) -> RelaySupervisor {
        RelaySupervisor::new(self.options(plan))
    }

    /// A relay that runs in front of this made-up relay program.
    async fn started(&self, server: &FakeRelay) -> RelaySupervisor {
        let port = server.port;
        let relay = self.relay(move |_| ChildPlan::port(port));
        relay.start().await;
        assert!(relay.is_running());
        relay
    }

    fn advance(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::Relaxed);
    }

    fn now(&self) -> i64 {
        self.clock.load(Ordering::Relaxed)
    }

    fn starts(&self) -> usize {
        self.children.borrow().len()
    }

    fn child(&self, index: usize) -> Rc<TestChild> {
        self.children.borrow()[index].clone()
    }

    fn logs(&self) -> Vec<String> {
        self.logs.borrow().clone()
    }
}

fn make_program(file: &str) {
    fs::write(file, "#!/bin/sh\n").unwrap();
    set_mode(file, 0o755).unwrap();
}

#[derive(Clone, Debug)]
pub(crate) struct RelayCall {
    method: String,
    pub(crate) path: String,
    authorization: String,
    host: String,
    pub(crate) body: String,
}

/// The HTTP routes of a made-up relay program.
#[derive(Clone)]
pub(crate) struct FakeRelay {
    port: u16,
    pub(crate) calls: Rc<RefCell<Vec<RelayCall>>>,
    routes: Rc<RefCell<HashMap<String, (u16, String)>>>,
}

impl FakeRelay {
    pub(crate) async fn new(routes: &[(&str, u16, Value)]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay = Self { port: listener.local_addr().unwrap().port(), calls: Rc::default(), routes: Rc::default() };
        for (route, status, body) in routes {
            relay.set(route, *status, body);
        }
        let server = relay.clone();
        spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let server = server.clone();
                spawn_local(async move { server.serve(stream).await.unwrap() });
            }
        });
        relay
    }

    /// Each start is a made-up relay process in front of this server.
    pub(crate) fn starter(&self, starts: &Rc<Cell<usize>>) -> StartRelay {
        let (port, starts) = (self.port, starts.clone());
        Box::new(move |command| {
            starts.set(starts.get() + 1);
            Ok(start_child(command, ChildPlan::port(port)).1)
        })
    }

    fn set(&self, route: &str, status: u16, body: &Value) {
        self.set_text(route, status, &js::stringify(body));
    }

    /// The route `*` is each route without an own answer.
    fn set_text(&self, route: &str, status: u16, body: &str) {
        self.routes.borrow_mut().insert(route.into(), (status, body.into()));
    }

    async fn serve(&self, mut stream: tokio::net::TcpStream) -> io::Result<()> {
        let mut bytes = Vec::new();
        let end = loop {
            if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                break end;
            }
            if stream.read_buf(&mut bytes).await? == 0 {
                return Ok(());
            }
        };
        let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
        let header = |name: &str| {
            let lines = head.lines().skip(1).filter_map(|line| line.split_once(": "));
            lines.filter(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.to_owned()).next()
        };
        let length: usize = header("content-length").map_or(0, |length| length.parse().unwrap());
        while bytes.len() < end + 4 + length {
            stream.read_buf(&mut bytes).await?;
        }
        let (method, rest) = head.split_once(' ').unwrap();
        let path = rest.split_once(' ').unwrap().0;
        self.calls.borrow_mut().push(RelayCall {
            method: method.into(),
            path: path.into(),
            authorization: header("authorization").unwrap_or_default(),
            host: header("host").unwrap_or_default(),
            body: String::from_utf8(bytes[end + 4..].to_vec()).unwrap(),
        });
        let answer = {
            let routes = self.routes.borrow();
            routes.get(&format!("{method} {path}")).or_else(|| routes.get("*")).cloned()
        };
        let (status, body) = answer.unwrap_or((404, r#"{"error":"Not found."}"#.into()));
        let head = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all((head + &body).as_bytes()).await?;
        stream.shutdown().await
    }

    fn last(&self) -> RelayCall {
        self.calls.borrow().last().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.calls.borrow().len()
    }
}

/// `{ sourceId, scopeTag, type, appId }`
fn target() -> Value {
    json!({ "sourceId": "codex", "scopeTag": SCOPE_TAG, "type": "codex", "appId": ID })
}

fn identity_of(machine_id: &str, target: &Value) -> Identity {
    let field = |name: &str| target[name].as_str().unwrap();
    let reference =
        format!("asb:1/{machine_id}/{}/{}/{}:{}", field("sourceId"), field("scopeTag"), field("type"), field("appId"));
    let parsed = parse_reference(&reference).unwrap();
    let kind: ReferenceType = parsed.kind();
    Identity {
        reference,
        machine_id: machine_id.into(),
        source_id: field("sourceId").into(),
        scope_tag: field("scopeTag").into(),
        kind,
        app_id: field("appId").into(),
    }
}

fn return_to(pid: u32) -> ReturnTarget {
    ReturnTarget {
        runtime_session_id: ID2.into(),
        pid,
        proc_start: "4242000".into(),
        messaging_socket_path: Some("/synthetic/run/4242.sock".into()),
        config_dir: "/synthetic/codex".into(),
    }
}

fn exact_sender() -> Value {
    json!({ "sessionId": ID2, "name": "codex-task", "mode": "prompting", "agent": "codex" })
}

fn exact_message(message_id: &str) -> Value {
    json!({ "msgId": message_id, "text": "hello", "hopChain": ["1".repeat(24)] })
}

fn exact_send(message_id: &str) -> ExactSend {
    ExactSend {
        identity: identity_of(B, &target()),
        sender: exact_sender().into(),
        message: exact_message(message_id).into(),
        remaining_ms: 10_000,
        return_to: return_to(4242),
        receipt_reference: None,
    }
}

fn new_id() -> String {
    asb_core::process::random_uuid()
}

/// `value` with this field.
fn with(value: &Value, name: &str, field: impl Into<Value>) -> Value {
    let mut value = value.clone();
    value[name] = field.into();
    value
}

fn receipt_of(message_id: &str, fields: Value) -> Value {
    let mut control = json!({ "action": "peer_message_status", "orig_msg_id": message_id, "status": "delivered" });
    control.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    json!({ "api": 2, "control": control })
}

fn units(text: &str) -> Units {
    text.into()
}

fn joined(parts: &[&str]) -> String {
    join(parts)
}

/// The relay of a machine in a group with one other, in front of a made-up relay program, for the tests of the whole switchboard.
#[cfg(target_os = "linux")]
pub(crate) struct StandIn {
    world: World,
    server: FakeRelay,
    pub(crate) relay: RelaySupervisor,
}

#[cfg(target_os = "linux")]
impl StandIn {
    /// `binder` is the engine of this machine, and `answer` is the other machine.
    pub(crate) async fn new(
        [own, other]: [&'static str; 2],
        clock: asb_engine::usage::Clock,
        binder: Option<Rc<dyn TargetBinder>>,
        answer: impl Fn(String, Lossless) -> LocalFuture<Option<PeerReply>> + 'static,
    ) -> Self {
        let mut world = World::new(&[]);
        world.group = Rc::new(TestGroup { own_id: own.into(), members: vec![member(other, "test")].into() });
        world.client.answer.replace(Rc::new(move |call: PeerCall| {
            let body = match call.body {
                Some(asb_engine::group::PeerBody::Json(body)) => body,
                _ => Lossless::Null,
            };
            let reply = answer(call.path, body);
            Box::pin(async move {
                let PeerReply { status, body } = reply.await.ok_or_else(|| lost(false))?;
                Ok(ClientReply { status, etag: String::new(), body, address: "10.0.0.2".into() })
            })
        }));
        let submitted = json!({ "outcome": "submitted" });
        let server =
            FakeRelay::new(&[("*", 200, json!({ "peers": [] })), ("POST /deliver-bound", 200, submitted)]).await;
        let port = server.port;
        let mut options = world.options(move |_| ChildPlan::port(port));
        options.now = clock;
        options.first_line_ms = 2_000;
        if let Some(binder) = binder {
            options.binder = binder;
        }
        let relay = RelaySupervisor::new(options);
        relay.start().await;
        assert!(relay.is_running());
        Self { world, server, relay }
    }

    /// The bodies of the writes to a session of this machine.
    pub(crate) fn writes(&self) -> Vec<Value> {
        let calls = self.server.calls.borrow();
        let writes = calls.iter().filter(|call| call.path == "/deliver-bound");
        writes.map(|call| js::parse(&call.body).unwrap()).collect()
    }

    /// The paths of the requests to the other machine without the reads of its list.
    pub(crate) fn requests(&self) -> Vec<String> {
        let calls = self.world.client.calls.borrow();
        calls.iter().filter(|call| call.path != "/peer/v1/peers").map(|call| call.path.clone()).collect()
    }
}
