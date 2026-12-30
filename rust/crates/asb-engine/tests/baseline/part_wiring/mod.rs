//! The switchboard and the whole engine (part 2D2): the ported tests that need more than one part. All data
//! is made up: the home of each test is a temporary folder, each program is a small shell script in it, and no test reads `/proc` for a session.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{self, File, FileTimes, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use asb_core::claude::registry::ClaudeRegistry;
use asb_core::js::{self, Lossless, Units};
use asb_core::machine_group::AsbVersion;
use asb_core::mcode::rows::live_sessions;
use asb_core::opencode_app::find_open_code_rune_handler;
use asb_core::path::dirname;
use asb_core::platform::{Env, Platform};
use asb_core::process::process_start;
use asb_core::sources::AppSource;
use asb_engine::gateway::{Gateway, GatewayOptions, PeerReply};
use asb_engine::group::{GroupOptions, MachineGroup};
use asb_engine::questions::{RequestStore, SOCKET_GRACE};
use asb_engine::relay::checks::Outcome as SendOutcome;
use asb_engine::relay::{ExactSend, OnDemandSession, RelayError};
use asb_engine::server::{OnPhoneDrop, Outcome, RelayActions};
use asb_engine::targets::Binding;
use asb_engine::usage::{Clock, LocalFuture};
use asb_engine::wake::{DesktopWake, WakeOptions};
use asb_engine::watchers::{FileWatch, OnEvent, Watch};
use asb_engine::wiring::{BoardParts, BoardRelay, Switchboard, SwitchboardOptions};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

use crate::part_group::{TestGateway, ready};
use crate::part_server::Answer;
use crate::support::{at, env, short_folder};

mod agent;
mod engine;
mod members;
mod open_session;
mod panics;
mod requests;
mod rows;
mod send_names;
mod sounds;
mod sources;
mod usage;
mod wakes;
mod world;

use world::World;

/// 2026-10-07T14:00:00Z
const NOW: i64 = 1_791_381_600_000;
const TOKEN: &str = "window-token";

fn run<T>(test: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(test))
}

/// Waits for a state that a program or another task changes; fails after 20 s.
async fn until(what: &str, is_there: impl Fn() -> bool) {
    for _ in 0..4_000 {
        if is_there() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{what}");
}

/// Moves the timers, not the clock of the engine, and lets the tasks go on.
async fn pass(ms: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(ms)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// A process that lives as long as the value, for a record of a live session. It also ends with the test program, which closes its input.
struct Holder {
    child: Child,
    start: String,
}

impl Holder {
    fn new() -> Self {
        let mut command = Command::new("/bin/cat");
        command.env_clear().stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        let child = asb_core::process::start(&mut command).unwrap();
        let start = process_start(child.id()).unwrap();
        Self { child, start }
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A made-up home. In each text, `<home>` is its folder, and `<pid:N>` and `<start:N>` are those of the process N.
struct Home {
    folder: TempDir,
    holders: Vec<Holder>,
}

impl Home {
    fn new() -> Self {
        Self::with_processes(5)
    }

    fn with_processes(count: usize) -> Self {
        Self { folder: short_folder(), holders: (0..count).map(|_| Holder::new()).collect() }
    }

    fn path(&self) -> &str {
        self.folder.path().to_str().unwrap()
    }

    fn at(&self, name: &str) -> String {
        at(&self.folder, name)
    }

    fn real(&self, text: &str) -> String {
        let mut text = text.replace("<home>", self.path());
        for (index, holder) in self.holders.iter().enumerate() {
            text = text.replace(&format!("<pid:{index}>"), &holder.child.id().to_string());
            text = text.replace(&format!("<start:{index}>"), &holder.start);
        }
        text
    }

    /// The variables of the engine. No test gives it one of the PC.
    fn env(&self) -> Env {
        env(&[
            ("HOME", self.path()),
            ("PATH", &self.at("bin")),
            ("XDG_CONFIG_HOME", &self.at(".config")),
            ("XDG_STATE_HOME", &self.at(".local/state")),
            ("XDG_DATA_HOME", &self.at(".local/share")),
            ("XDG_CACHE_HOME", &self.at(".cache")),
            ("XDG_RUNTIME_DIR", &self.at("run")),
            // No link handler of the PC.
            ("XDG_DATA_DIRS", &self.at("share")),
            ("LANG", "C.UTF-8"),
        ])
    }

    fn put(&self, name: &str, text: &str, at_ms: i64, mode: u32) {
        let file = self.real(name);
        fs::create_dir_all(dirname(&file)).unwrap();
        fs::write(&file, self.real(text)).unwrap();
        fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
        set_time(&file, at_ms);
    }

    fn append(&self, name: &str, text: &str, at_ms: i64) {
        let file = self.real(name);
        File::options().append(true).open(&file).unwrap().write_all(self.real(text).as_bytes()).unwrap();
        set_time(&file, at_ms);
    }

    fn folder(&self, name: &str, mode: u32) {
        fs::create_dir_all(self.real(name)).unwrap();
        fs::set_permissions(self.real(name), Permissions::from_mode(mode)).unwrap();
    }

    fn sql(&self, name: &str, text: &str) {
        fs::create_dir_all(dirname(&self.real(name))).unwrap();
        Connection::open(self.real(name)).unwrap().execute_batch(&self.real(text)).unwrap();
    }

    fn remove(&self, name: &str) {
        let _ = fs::remove_file(self.real(name));
    }

    /// The record of the process N in the registry of this Claude folder.
    fn record(&self, holder: usize, folder: &str, fields: &Value, at_ms: i64) {
        let Holder { child, start } = &self.holders[holder];
        let mut record = json!({ "pid": child.id(), "procStart": start });
        record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        self.put(&format!("{folder}/sessions/{}.json", child.id()), &js::stringify(&record), at_ms, 0o600);
    }

    /// A process in the made-up `/proc`.
    fn process(&self, pid: u32, name: &str, parent: u32) {
        self.put(&format!("<home>/proc/{pid}/stat"), &format!("{pid} ({name}) S {parent} 1 1"), NOW, 0o600);
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.at(name)).unwrap_or_default()
    }
}

fn set_time(file: &str, at_ms: i64) {
    let time = UNIX_EPOCH + Duration::from_millis(at_ms.try_into().unwrap());
    File::open(file).unwrap().set_times(FileTimes::new().set_accessed(time).set_modified(time)).unwrap();
}

#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(AtomicI64::new(NOW)))
    }

    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    fn add(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }

    fn clock(&self) -> Clock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}

/// The message relay: it only writes down its calls.
struct TestRelay {
    calls: RefCell<Vec<Value>>,
    is_running: Cell<bool>,
    opens_on_demand: Cell<bool>,
    sent: Cell<SendOutcome>,
    delivered: Cell<SendOutcome>,
    /// The Claude folder with proxy rows.
    home: String,
}

impl TestRelay {
    fn new(home: &Home) -> Rc<Self> {
        Rc::new(Self {
            calls: RefCell::default(),
            is_running: Cell::new(true),
            opens_on_demand: Cell::new(true),
            sent: Cell::new(SendOutcome::Submitted),
            delivered: Cell::new(SendOutcome::Submitted),
            home: home.at(".claude"),
        })
    }
}

fn no_call<T: 'static>() -> LocalFuture<T> {
    panic!("no test calls it")
}

impl RelayActions for TestRelay {
    fn homes(&self, _: Vec<AppSource>) -> Outcome<Lossless> {
        no_call()
    }

    fn remote_peers(&self) -> Lossless {
        json!({ "peers": [] }).into()
    }

    fn send_receipt(&self, _: Lossless, _: OnPhoneDrop) -> LocalFuture<PeerReply> {
        no_call()
    }

    fn send(&self, _: Lossless) -> LocalFuture<PeerReply> {
        no_call()
    }

    fn status(&self) -> Lossless {
        json!({ "running": self.is_running.get() }).into()
    }

    fn is_running(&self) -> bool {
        self.is_running.get()
    }

    fn deliver_bound_phone(
        &self,
        binding: Binding,
        sender: Lossless,
        message: Lossless,
        phone_input: Units,
    ) -> LocalFuture<Result<SendOutcome, RelayError>> {
        let call = json!(["deliver", binding, sender.to_value(), message.to_value(), phone_input.to_string_lossy()]);
        self.calls.borrow_mut().push(call);
        ready(Ok(self.delivered.get()))
    }
}

impl BoardRelay for TestRelay {
    fn home_paths(&self, sources: Vec<AppSource>) -> Outcome<Vec<String>> {
        let ids: Vec<String> = sources.iter().map(AppSource::id).collect();
        self.calls.borrow_mut().push(json!(["homes", ids]));
        ready(Ok(vec![self.home.clone()]))
    }

    fn open_on_demand(&self, session: OnDemandSession) -> LocalFuture<bool> {
        let OnDemandSession { identity, session_ids, name } = session;
        let session = json!({ "identity": identity, "sessionIds": session_ids, "name": name.to_string_lossy() });
        self.calls.borrow_mut().push(json!(["openOnDemand", session]));
        ready(self.opens_on_demand.get())
    }

    fn send_exact(&self, send: ExactSend) -> LocalFuture<SendOutcome> {
        let ExactSend { identity, sender, message, remaining_ms, return_to, receipt_reference } = send;
        let mut receiver = json!({ "runtimeSessionId": return_to.runtime_session_id, "pid": return_to.pid,
            "procStart": return_to.proc_start });
        if let Some(socket) = return_to.messaging_socket_path {
            receiver["messagingSocketPath"] = socket.into();
        }
        receiver["configDir"] = return_to.config_dir.into();
        let mut call = json!({ "identity": identity, "sender": sender.to_value(), "message": message.to_value(),
            "remainingMs": remaining_ms, "returnTo": receiver });
        if let Some(reference) = receipt_reference {
            call["receiptReference"] = reference.into();
        }
        self.calls.borrow_mut().push(json!(["sendExact", call]));
        ready(self.sent.get())
    }
}

/// No event of a file comes to the board: a scan starts only when a test asks for it.
struct NoWatch;

impl FileWatch for NoWatch {
    fn watch(&self, _: &str, _: bool, _: OnEvent) -> io::Result<Watch> {
        Err(io::Error::other("no watches"))
    }
}

/// The options of a switchboard in this home, with no process of the PC and no wait of a wake that ends by itself.
fn options_in(home: &Home, clock: &TestClock, logs: &Rc<RefCell<Vec<String>>>) -> SwitchboardOptions {
    let env = home.env();
    let version = AsbVersion { version: "1.26.0".to_owned(), ..AsbVersion::default() };
    let group =
        GroupOptions { now: clock.clock(), ..GroupOptions::new(&home.at("group.json"), version.clone(), "desk") };
    let group = MachineGroup::new(group);
    group.set_gateway(Rc::new(TestGateway::new("a", "10.0.0.1")));
    let phone = GatewayOptions::new(9, &version.version, "desk", env.clone(), home.path());
    let parts = BoardParts {
        claude_registry: Arc::default(),
        group,
        relay: TestRelay::new(home),
        phone: Rc::new(Gateway::new(phone).unwrap()),
        run_bridge: Rc::new(|_| ready(Err(io::Error::other("no bridge")))),
    };
    let mut options = SwitchboardOptions::new(&env, home.path(), &home.at("asb"), version, parts).unwrap();
    options.platform = Platform::Linux;
    options.now = clock.clock();
    options.requests = RequestStore::new(clock.clock(), SOCKET_GRACE);
    options.source_token = TOKEN.to_owned();
    isolate(&mut options, home, clock, logs);
    options
}

/// The tools of the options see no process and no program of the PC, and no file event starts a scan.
fn isolate(options: &mut SwitchboardOptions, home: &Home, clock: &TestClock, logs: &Rc<RefCell<Vec<String>>>) {
    let (env, proc_dir) = (home.env(), home.at("proc"));
    options.watch = Rc::new(NoWatch);
    options.load_tools.proc_dir = proc_dir.clone();
    options.open_tools.kitty_tools.proc_dir = proc_dir.clone();
    options.open_tools.mcode.proc_dir = proc_dir.clone();
    // No test may reach a real kitty: the search of these uses the variables of the PC.
    let no_kitty: asb_engine::load::Kitty = Arc::new(|_| Err(asb_core::process::RunError::default()));
    options.load_tools.kitty = no_kitty.clone();
    options.open_tools.kitty = no_kitty.clone();
    options.open_tools.agy_kitty = no_kitty;
    options.resume_tools.proc_dir = proc_dir.clone();
    options.mcode_tools.proc_dir = proc_dir.clone();
    let mcode_proc_dir = proc_dir.clone();
    options.mcode_tools.live_sessions =
        Box::new(move |()| live_sessions(Platform::Linux, &mcode_proc_dir, &asb_core::process::run_command));
    options.kitty_tools.proc_dir = proc_dir.clone();
    // The answer that the program keeps is for its one engine.
    let (rune_env, rune_home) = (env.clone(), home.path().to_owned());
    let find_rune = Arc::new(move || find_open_code_rune_handler(&rune_env, &rune_home, Platform::Linux));
    options.load_tools.find_rune = find_rune.clone();
    options.open_tools.find_rune = find_rune;
    options.wake = DesktopWake::new(wake_options(home, clock, logs, options.parts.claude_registry.clone()));
}

fn wake_options(
    home: &Home,
    clock: &TestClock,
    logs: &Rc<RefCell<Vec<String>>>,
    registry: Arc<ClaudeRegistry>,
) -> WakeOptions {
    let lines = logs.clone();
    WakeOptions {
        proc_dir: home.at("proc"),
        now: clock.clock(),
        poll: Duration::from_secs(1_000_000),
        idle: Duration::from_secs(1_000_000),
        grace: Duration::from_secs(1_000_000),
        stall: Duration::from_secs(1_000_000),
        log: Box::new(move |line| lines.borrow_mut().push(line.to_owned())),
        ..WakeOptions::new(&home.env(), home.path(), registry)
    }
}

type Headers<'a> = &'a [(&'a str, &'a str)];

/// The requests to a server on this port, as a program of ASB sends them.
#[derive(Clone, Copy)]
struct Client {
    port: u16,
    token: &'static str,
}

impl Client {
    async fn of(board: &Switchboard) -> Self {
        Self::at(board.server().listen(0).await.unwrap().port())
    }

    fn at(port: u16) -> Self {
        Self { port, token: TOKEN }
    }

    async fn send(self, method: &str, path: &str, headers: Headers<'_>, body: Option<&str>) -> Answer {
        let Self { port, token } = self;
        let mut head = format!("{method} {path} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nx-asb-source-token: {token}\r\n");
        if method == "POST" {
            head.push_str(&format!("origin: http://127.0.0.1:{port}\r\n"));
        }
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if let Some(body) = body {
            head.push_str(&format!("content-length: {}\r\n", body.len()));
        }
        head.push_str("connection: close\r\n\r\n");
        head.push_str(body.unwrap_or_default());
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        let mut data = Vec::new();
        stream.read_to_end(&mut data).await.unwrap();
        Answer::read(&data)
    }

    /// A connection with an open stream of events.
    async fn stream(self, path: &str) -> TcpStream {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let head = format!("GET {path} HTTP/1.1\r\nhost: 127.0.0.1:{}\r\n\r\n", self.port);
        stream.write_all(head.as_bytes()).await.unwrap();
        // It is there from its first event on.
        assert_eq!(stream.peek(&mut [0; 1]).await.unwrap(), 1);
        stream
    }

    async fn get(self, path: &str) -> Answer {
        self.send("GET", path, &[], None).await
    }

    async fn post(self, path: &str, body: &Value) -> Answer {
        self.send("POST", path, &[], Some(&js::stringify(body))).await
    }
}

/// drawer.test.mjs 485 and switchboard.test.mjs 1111: exercise the actual opener and marks together.
#[test]
fn only_a_successful_open_without_persistent_unread_clears_the_drawer() {
    run(async {
        let home = Home::new();
        let id = "local_00000000-0000-4000-8000-000000000001";
        home.put(&format!("<home>/.config/Claude/claude-code-sessions/a/b/{id}.json"),
            &js::stringify(&json!({"sessionId":id,"cliSessionId":"00000000-0000-4000-8000-000000000501","title":"Test","cwd":"<home>","createdAt":NOW-1000,"lastActivityAt":NOW})), NOW, 0o600);
        let board = Switchboard::new(options_in(&home, &TestClock::new(), &Rc::default()));
        let client = Client::of(&board).await;
        let base = format!("/api/threads/claude-desktop-code%3A{id}");
        let dashboard = "/api/dashboard?force=1";
        let row = client.get(dashboard).await.json()["threads"][0].clone();
        assert_eq!(row["externalId"], id);
        for persistent in [false, true] {
            assert_eq!(client.post("/api/settings/unread", &json!({"persistentUnread":persistent})).await.status, 200);
            assert_eq!(client.post(&format!("{base}/mark-unread"), &json!({})).await.status, 200);
            assert_eq!(client.post(&format!("{base}/drawer-in"), &json!({})).await.status, 200);
            let open = format!("{base}/open");
            if !persistent {
                assert_ne!(client.post(&open, &json!({})).await.status, 200);
                assert_eq!(client.get(dashboard).await.json()["threads"][0]["drawer"], true);
                home.put("<home>/bin/xdg-open", "#!/bin/sh\nexit 0\n", NOW, 0o755);
            }
            let response = client.post(&open, &json!({})).await;
            assert_eq!(response.status, 200, "{}", response.json());
            assert_eq!(client.get(dashboard).await.json()["threads"][0]["drawer"], persistent);
        }
        board.close().await;
    });
}

#[test]
fn local_and_member_rows_share_one_message_switch_read_per_scan() {
    run(async {
        let home = Home::new();
        let mut options = options_in(&home, &TestClock::new(), &Rc::default());
        let reads = Rc::new(Cell::new(0));
        let count = reads.clone();
        options.message_ready = Rc::new(move || {
            count.set(count.get() + 1);
            count.get() == 1
        });
        let board = Switchboard::new(options);
        for expected in 1..=2 {
            board.server().snapshot().load(true).await.unwrap();
            assert_eq!(reads.get(), expected);
        }
        board.close().await;
    });
}

fn phones(home: &Home, seen_at_ms: &Value, is_paired: bool) {
    let device = json!({ "id": "a1b2c3d4e5f6", "name": "Pixel", "tokenSha256": "c".repeat(64), "createdAtMs": 1, "lastSeenAtMs": seen_at_ms });
    let devices = if is_paired { vec![device] } else { vec![] };
    let settings = json!({ "schema": 2, "enabled": false, "bindAddresses": [], "port": 4630, "devices": devices });
    home.put("<home>/.config/asb/phone.json", &settings.to_string(), NOW, 0o600);
}
