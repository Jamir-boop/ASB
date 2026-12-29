//! One tray on its own bus, with its own home and a made-up engine: the Rust form of `Run` in `fixtures/make-board-start-tray.py`, with the same programs and
//! results. It never uses the bus of the user.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Permissions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use asb_core::folder;
use gio::prelude::*;
use gio::{Cancellable, DBusCallFlags, DBusConnection, DBusConnectionFlags, DBusNodeInfo, DBusSignalFlags};
use glib::{MainContext, Variant};
use serde_json::{Map, Value, json};

pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const PANEL: &str = "local.asb.AgentSwitchBoard.Panel";
const LIMIT: Duration = Duration::from_secs(30);

/// The tray in the folders of an installed package
static PACKAGE: LazyLock<PathBuf> = LazyLock::new(|| {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tray-package");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::hard_link(env!("CARGO_BIN_EXE_asb-tray"), root.join("bin/asb-tray")).unwrap();
    root
});

pub fn program() -> PathBuf {
    PACKAGE.join("bin/asb-tray")
}

pub struct Bus {
    pub address: String,
    process: Child,
}

impl Bus {
    pub fn new(folder: &Path, policy: &str) -> Self {
        let (config, socket) = (folder.join("bus.conf"), folder.join("bus"));
        let text = format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:path={}</listen><auth>EXTERNAL</auth><policy context="default"><allow send_destination="*" eavesdrop="true"/>
<allow eavesdrop="true"/><allow own="*"/>{policy}</policy></busconfig>"#,
            socket.display()
        );
        fs::write(&config, text).unwrap();
        let mut command = Command::new("dbus-daemon");
        command.arg(format!("--config-file={}", config.display())).args([
            "--nofork",
            "--nopidfile",
            "--print-address=1",
        ]);
        let mut process = command
            .env_clear()
            .env("HOME", folder)
            .env("XDG_RUNTIME_DIR", folder)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert!(line.contains(socket.to_str().unwrap()), "{line}");
        Self { address: format!("unix:path={}", socket.display()), process }
    }

    pub fn connect(&self) -> DBusConnection {
        let flags = DBusConnectionFlags::AUTHENTICATION_CLIENT | DBusConnectionFlags::MESSAGE_BUS_CONNECTION;
        DBusConnection::for_address_sync(&self.address, flags, None, Cancellable::NONE).unwrap()
    }

    pub fn own(connection: &DBusConnection, name: &str) {
        let (bus, path) = ("org.freedesktop.DBus", "/org/freedesktop/DBus");
        let arguments = (name, 4u32).to_variant();
        let flags = DBusCallFlags::NONE;
        connection
            .call_sync(Some(bus), path, bus, "RequestName", Some(&arguments), None, flags, 5000, Cancellable::NONE)
            .unwrap();
    }

    fn end(&mut self) {
        let _ = self.process.kill();
        self.process.wait().unwrap();
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        self.end();
    }
}

#[derive(Default)]
struct EngineState {
    /// The raw reply of each route, `*` for all others. `hang` never answers, and `reset` ends the connection with an error.
    replies: Map<String, Value>,
    requests: Vec<Value>,
    active: usize,
    held: Vec<TcpStream>,
}

struct Engine {
    port: u16,
    state: Arc<Mutex<EngineState>>,
}

impl Engine {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(EngineState::default()));
        let shared = state.clone();
        // A last local connection wakes accept after the test drops its state.
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                if Arc::strong_count(&shared) == 1 {
                    break;
                }
                let state = shared.clone();
                state.lock().unwrap().active += 1;
                std::thread::spawn(move || {
                    answer(client, &state);
                    state.lock().unwrap().active -= 1;
                });
            }
        });
        Self { port, state }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let old = std::mem::take(&mut self.state);
        drop(old);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}
/// A text of Python with one character for each byte
fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|character| u8::try_from(character).unwrap()).collect()
}

fn answer(mut client: TcpStream, state: &Mutex<EngineState>) {
    let mut reader = BufReader::new(client.try_clone().unwrap());
    let mut lines = Vec::new();
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
        lines.push(line.trim_end().to_owned());
        line.clear();
    }
    let Some((first, headers)) = lines.split_first() else { return };
    let headers = headers.iter().map(|header| header.split_once(':').unwrap());
    let mut headers: Vec<String> =
        headers.map(|(name, value)| format!("{}: {}", name.to_lowercase(), value.trim())).collect();
    headers.sort();
    let length = headers.iter().find_map(|header| header.strip_prefix("content-length: "));
    let mut body = vec![0; length.map_or(0, |length| length.parse().unwrap())];
    reader.read_exact(&mut body).unwrap();
    let route = first.split(' ').nth(1).unwrap();
    let mut state = state.lock().unwrap();
    let reply = state.replies.get(route).or_else(|| state.replies.get("*")).and_then(Value::as_str);
    let reply = reply.map_or_else(|| ok(r#"{"running":false}"#), str::to_owned);
    state.requests.push(json!([first, headers, String::from_utf8(body).unwrap()]));
    match reply.as_str() {
        "hang" => state.held.push(client),
        "reset" => end_with_error(&client),
        _ => client.write_all(&latin1(&reply)).unwrap(),
    }
}

/// The close of the connection then sends a reset.
#[allow(unsafe_code)]
fn end_with_error(client: &TcpStream) {
    let linger = libc::linger { l_onoff: 1, l_linger: 0 };
    // The standard library has no stable form of this call. The value lives until the call returns, and the size is its size.
    let result = unsafe {
        libc::setsockopt(
            client.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&raw const linger).cast(),
            size_of::<libc::linger>() as libc::socklen_t,
        )
    };
    assert_eq!(result, 0);
}

pub fn reply(body: &str, status: &str) -> String {
    format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

pub fn ok(body: &str) -> String {
    reply(body, "200 OK")
}

/// How many requests, signals, registrations, launches, and lines of errors a step causes. The test waits for them, so a slow PC changes no result.
pub type Counts = [usize; 5];

pub const FIELDS: [&str; 5] = ["requests", "signals", "registrations", "launches", "errors"];

struct Run<'a> {
    program: &'a Value,
    folder: tempfile::TempDir,
    engine: Engine,
    bus: Bus,
    client: DBusConnection,
    _subscription: gio::SignalSubscription,
    signals: Rc<RefCell<Vec<Value>>>,
    registrations: Rc<RefCell<Vec<String>>>,
    names: HashMap<String, DBusConnection>,
    /// The parent of the tray, or the tray itself
    tray: Child,
    other_engine: Option<Child>,
    pid: u32,
}

/// What the start of a program and each of its steps cause, and the text of stdout. `counts` has one entry for the start and one for each step.
pub fn play(program: &Value, counts: &[Counts]) -> Vec<Value> {
    MainContext::new().with_thread_default(|| Run::new(program).play(counts)).unwrap()
}

impl<'a> Run<'a> {
    fn new(program: &'a Value) -> Self {
        let folder = tempfile::Builder::new().prefix("asb-tray-").tempdir().unwrap();
        let path = folder.path();
        fs::create_dir(path.join("bin")).unwrap();
        for name in ["asb", "bin/systemd-run"] {
            fs::write(path.join(name), include_str!("launcher.sh")).unwrap();
            fs::set_permissions(path.join(name), Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(path.join("plain"), "no program").unwrap();
        let engine = Engine::new();
        let bus = Bus::new(path, program["policy"].as_str().unwrap_or_default());
        let client = bus.connect();
        let signals = Rc::new(RefCell::new(Vec::new()));
        let seen = signals.clone();
        let keep = move |signal: gio::DBusSignalRef| {
            if !signal.interface_name.starts_with("org.freedesktop.DBus") {
                let text = signal.parameters.print(true).to_string();
                seen.borrow_mut().push(json!([signal.object_path, signal.interface_name, signal.signal_name, text]));
            }
        };
        let flags = DBusSignalFlags::NONE;
        let subscription = client.subscribe_to_signal(None, None, None, None, None, flags, keep);
        let mut other_engine = None;
        if program["parent"] == "other" {
            other_engine = Some(isolated("sleep", path).arg("100").spawn().unwrap());
        }
        let mut engine_pid = other_engine.as_ref().map_or(std::process::id(), Child::id);
        if program["parent"] == "gone" {
            let mut gone = isolated("true", path).spawn().unwrap();
            gone.wait().unwrap();
            engine_pid = gone.id();
        }
        let tray = start_tray(program, path, &bus, engine.port, engine_pid);
        let registrations = Rc::default();
        Self {
            program,
            folder,
            engine,
            bus,
            client,
            _subscription: subscription,
            signals,
            registrations,
            names: HashMap::new(),
            tray,
            other_engine,
            pid: 0,
        }
    }

    fn is_grandchild(&self) -> bool {
        self.program["parent"] == "shell"
    }

    fn play(mut self, counts: &[Counts]) -> Vec<Value> {
        if let Some(first) = self.program["first"].as_str() {
            self.engine.state.lock().unwrap().replies.insert("*".into(), first.into());
        }
        self.pid = self.printed_pid(0);
        if self.program["taken"] == true {
            let taken = self.bus.connect();
            Bus::own(&taken, &format!("{ITEM}-{}-1", self.pid));
            self.names.insert("taken".into(), taken);
        }
        for step in self.program["before"].as_array().into_iter().flatten() {
            self.act(step);
        }
        writeln!(self.tray.stdin.as_mut().unwrap(), "go").unwrap();
        if self.is_grandchild() {
            self.pid = self.printed_pid(1);
        }
        let steps = self.program["steps"].as_array().unwrap();
        assert_eq!(counts.len(), steps.len() + 1, "one entry for the start and one for each step");
        let mut results = vec![self.result(None, counts[0])];
        for (step, counts) in steps.iter().zip(&counts[1..]) {
            if results.last().unwrap().get("code").is_some() {
                break;
            }
            results.push(self.result(Some(step), *counts));
        }
        let output = self.text("stdout");
        let own_lines = if self.is_grandchild() { 2 } else { 1 };
        results.push(json!({ "stdout": output.split('\n').skip(own_lines).collect::<Vec<_>>().join("\n") }));
        results
    }

    /// The shell tells the PID of itself, and then the one of the tray.
    fn printed_pid(&mut self, line: usize) -> u32 {
        let file = self.folder.path().join("stdout");
        let text = move || fs::read_to_string(&file).unwrap();
        let shown = text.clone();
        assert!(self.wait_until(LIMIT, |_| shown().matches('\n').count() > line));
        text().lines().nth(line).unwrap().parse().unwrap()
    }

    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.folder.path().join(name)).unwrap()
    }

    fn wait_until(&mut self, limit: Duration, is_done: impl Fn(&mut Self) -> bool) -> bool {
        let start = Instant::now();
        loop {
            while MainContext::ref_thread_default().iteration(false) {}
            if is_done(self) {
                return true;
            }
            if start.elapsed() > limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn is_ended(&mut self) -> bool {
        if self.is_grandchild() {
            !Path::new(&format!("/proc/{}", self.pid)).exists()
        } else {
            self.tray.try_wait().unwrap().is_some()
        }
    }

    fn launches(&self) -> HashSet<PathBuf> {
        let names = folder::read_dir_sorted(self.folder.path()).unwrap();
        names.into_iter().map(PathBuf::from).filter(|name| name.to_string_lossy().starts_with("launch-")).collect()
    }

    fn errors(&self) -> Vec<String> {
        self.text("stderr").lines().map(str::to_owned).collect()
    }

    fn clean(&self, text: &str) -> String {
        let port = format!("127.0.0.1:{}", self.engine.port);
        text.replace(PACKAGE.to_str().unwrap(), "<root>")
            .replace(self.folder.path().to_str().unwrap(), "<folder>")
            .replace(&port, "127.0.0.1:<port>")
            .replace(&format!("-{}-1", self.pid), "-<pid>-1")
    }

    fn act(&mut self, step: &Value) -> Option<String> {
        let part = |index: usize| step[index].as_str().unwrap();
        match part(0) {
            "call" => {
                let arguments = Variant::parse(None, part(4)).unwrap();
                let name = format!("{ITEM}-{}-1", self.pid);
                let reply = self.client.call_sync(
                    Some(&name),
                    part(1),
                    part(2),
                    part(3),
                    Some(&arguments),
                    None,
                    DBusCallFlags::NO_AUTO_START,
                    10_000,
                    Cancellable::NONE,
                );
                return Some(match reply {
                    Ok(reply) => self.clean(&reply.print(true)),
                    Err(error) => self.clean(error.message()),
                });
            }
            "own" => {
                let connection = self.bus.connect();
                if part(1) == "watcher" {
                    self.register_watcher(&connection, part(2).to_owned());
                }
                Bus::own(&connection, if part(1) == "watcher" { WATCHER } else { PANEL });
                self.names.insert(part(1).into(), connection);
            }
            "release" => self.names.remove(part(1)).unwrap().close_sync(Cancellable::NONE).unwrap(),
            "signal" => {
                let done = isolated("kill", self.folder.path())
                    .args([&format!("-{}", &part(1)[3..]), &self.pid.to_string()])
                    .status();
                assert!(done.unwrap().success());
            }
            // The tray can start no new thread, or as many as before.
            "threads" => {
                let limits = |arguments: &[&str]| {
                    let mut command = isolated("prlimit", self.folder.path());
                    let output = command.args(["--pid", &self.pid.to_string()]).args(arguments).output().unwrap();
                    assert!(output.status.success());
                    String::from_utf8(output.stdout).unwrap()
                };
                let hard = limits(&["--nproc", "--output=HARD", "--noheadings"]);
                let soft = if part(1) == "none" { "1" } else { hard.trim() };
                limits(&[&format!("--nproc={soft}:")]);
            }
            "bus" => self.bus.end(),
            "engine" => {
                let engine = self.other_engine.as_mut().unwrap_or(&mut self.tray);
                engine.kill().unwrap();
                engine.wait().unwrap();
            }
            kind => panic!("{kind}"),
        }
        None
    }

    fn register_watcher(&self, connection: &DBusConnection, answer: String) {
        let xml = format!(
            r#"<node><interface name="{WATCHER}"><method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method></interface></node>"#
        );
        let node = DBusNodeInfo::for_xml(&xml).unwrap();
        let registrations = self.registrations.clone();
        connection
            .register_object("/StatusNotifierWatcher", &node.interfaces()[0])
            .method_call(move |_, _, _, _, _, arguments, invocation| {
                registrations.borrow_mut().push(arguments.print(true).to_string());
                match answer.as_str() {
                    "ok" => invocation.return_value(None),
                    "error" => invocation.return_dbus_error("org.example.Error", "No icon, please."),
                    _ => {}
                }
            })
            .build()
            .unwrap();
    }

    fn counts(&self) -> Counts {
        let requests = self.engine.state.lock().unwrap().requests.len();
        let (signals, registrations) = (self.signals.borrow().len(), self.registrations.borrow().len());
        [requests, signals, registrations, self.launches().len(), self.errors().len()]
    }

    /// What the start or one step causes
    fn result(&mut self, step: Option<&Value>, wanted: Counts) -> Value {
        let is_engine_end = step.is_some_and(|step| step[0][0] == "engine");
        let (old_counts, old_launches) =
            if step.is_some() { (self.counts(), self.launches()) } else { Default::default() };
        let mut found = Map::new();
        if let Some(step) = step {
            let replies = step[1].as_object().unwrap();
            self.engine.state.lock().unwrap().replies = replies.clone();
            if let Some(mut reply) = self.act(&step[0]) {
                // An answer to `Introspect` names the version of GLib, and the fixture has this one.
                if let Some((start, rest)) = reply.split_once("<!-- GDBus ")
                    && let Some((_, end)) = rest.split_once(" -->")
                {
                    reply = format!("{start}<!-- GDBus 2.84.4 -->{end}");
                }
                found.insert("reply".into(), reply.into());
            }
            if replies.values().any(|reply| reply == "hang") {
                self.wait_until(Duration::from_millis(5400), |_| false);
            }
        }
        let is_end = match step {
            None => self.program.get("exit").is_some(),
            // The shell starts the tray with a SIGINT that is ignored.
            Some(step) if step[0][0] == "signal" => !self.is_grandchild(),
            Some(step) => matches!(step[0][0].as_str(), Some("bus" | "engine")),
        };
        let acted = Instant::now();
        if is_end {
            self.wait_until(LIMIT, Self::is_ended);
        }
        if is_engine_end {
            // The death signal ends the tray at once, and the check of the engine only after its 5 s.
            assert!(acted.elapsed() < Duration::from_secs(8), "tray missed the first engine check");
            found.insert("waited".into(), (acted.elapsed() > Duration::from_secs(2)).into());
        }
        let last_counts = RefCell::new((Counts::default(), Instant::now()));
        self.wait_until(LIMIT, |run| {
            let counts = run.counts();
            let mut last = last_counts.borrow_mut();
            if last.0 != counts || run.engine.state.lock().unwrap().active > 0 {
                *last = (counts, Instant::now());
            }
            let has_all = (0..5).all(|index| counts[index] >= old_counts[index] + wanted[index]);
            has_all && last.1.elapsed() > Duration::from_millis(100)
        });
        let requests = self.engine.state.lock().unwrap().requests[old_counts[0]..].to_vec();
        let mut requests: Vec<Value> = requests.iter().map(|request| self.clean_request(request)).collect();
        requests.sort_by_key(Value::to_string);
        let signals = self.signals.borrow()[old_counts[1]..].to_vec();
        let records = self.registrations.borrow();
        let registrations = records[old_counts[2]..].iter().map(|text| self.clean(text).into());
        let registrations: Vec<Value> = registrations.collect();
        drop(records);
        let launches = self.launches();
        let mut launches: Vec<Value> = launches.difference(&old_launches).map(|name| self.launch(name)).collect();
        launches.sort_by_key(Value::to_string);
        let mut errors: Vec<String> = self.errors()[old_counts[4]..]
            .iter()
            .map(|line| self.clean(line))
            .filter(|line| !line.is_empty())
            .collect();
        errors.sort();
        let errors = errors.into_iter().map(Value::from).collect();
        for (name, values) in FIELDS.into_iter().zip([requests, signals, registrations, launches, errors]) {
            if !values.is_empty() {
                found.insert(name.into(), values.into());
            }
        }
        if self.is_ended() {
            let status = (!self.is_grandchild()).then(|| self.tray.wait().unwrap());
            let code = status.map(|status| status.code().unwrap_or_else(|| -status.signal().unwrap()));
            found.insert("code".into(), code.map_or_else(|| "gone".into(), Value::from));
            if step.is_none() {
                // The end of the program can come before the request of its tooltip.
                found.remove("requests");
            }
        }
        found.into()
    }

    fn clean_request(&self, request: &Value) -> Value {
        let version = |header: &str| header.strip_prefix("user-agent: Python-urllib/").map(str::to_owned);
        let headers = request[1].as_array().unwrap().iter().map(|header| self.clean(header.as_str().unwrap()));
        let headers: Vec<String> = headers
            .map(|header| version(&header).map_or(header, |_| "user-agent: Python-urllib/<version>".to_owned()))
            .collect();
        json!([request[0], headers, request[2]])
    }

    /// The arguments, the environment, the open files, and the signals that the launcher got
    fn launch(&self, name: &Path) -> Value {
        let text = String::from_utf8_lossy(&fs::read(self.folder.path().join(name)).unwrap()).into_owned();
        let parts: Vec<Vec<&str>> =
            text.split("--\n").map(|part| part.trim_matches('\n').split('\n').collect()).collect();
        let files = parts[2].iter().filter(|line| !line.ends_with("/asb") && !line.ends_with("/systemd-run"));
        let files = files.copied().collect::<Vec<_>>().join("\n");
        let environment = environment(&self.clean(&parts[1].join("\n")));
        json!([self.clean(&parts[0].join("\n")), environment, files, parts[3].join("\n")])
    }
}

/// The variables in the order of their names, without the ones that some shells add. The shell between the test and the tray changes the order.
pub fn environment(text: &str) -> String {
    let own = ["_=", "SHLVL=", "OLDPWD="];
    let mut lines: Vec<&str> = text.lines().filter(|line| !own.iter().any(|name| line.starts_with(name))).collect();
    lines.sort_unstable();
    lines.join("\n")
}

fn start_tray(program: &Value, folder: &Path, bus: &Bus, port: u16, engine_pid: u32) -> Child {
    let is_grandchild = program["parent"] == "shell";
    // The shell tells the PID before the tray starts. As the engine, it stays the parent.
    let script = if is_grandchild {
        r#"echo $$; read go; ASB_ENGINE_PID=$$ "$@" 3>&- <&0 & echo $!; wait"#
    } else {
        r#"echo $$; read go; exec "$@""#
    };
    let path = folder.to_str().unwrap();
    let mut env: HashMap<String, String> = [
        ("PATH", format!("{path}/bin:/usr/bin:/bin")),
        ("HOME", path.into()),
        ("XDG_RUNTIME_DIR", path.into()),
        ("LANG", "C.UTF-8".into()),
        ("DBUS_SESSION_BUS_ADDRESS", bus.address.clone()),
        ("ASB_ENGINE_PID", engine_pid.to_string()),
        ("ASB_ENGINE_URL", format!("http://127.0.0.1:{port}")),
        ("ASB_SOURCE_TOKEN", "ab".repeat(32)),
        ("ASB_LAUNCHER", format!("{path}/asb")),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into();
    for (name, value) in program["env"].as_object().into_iter().flatten() {
        match value.as_str() {
            Some(value) => env.insert(name.clone(), value.replace("<folder>", path)),
            None => env.remove(name),
        };
    }
    let file = |name: &str| File::create(folder.join(name)).unwrap();
    let mut errors = file("stderr");
    if program["full"] == true {
        errors = File::options().write(true).open("/dev/full").unwrap();
    }
    // A shell ignores these two signals for a test run in its background, and the tray would get that too. The calls install no handler.
    #[allow(unsafe_code)]
    for signal in [libc::SIGINT, libc::SIGQUIT] {
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
    let mut command = Command::new("sh");
    assert!(env.get("INVOCATION_ID").is_none_or(String::is_empty) || env["PATH"].starts_with(&format!("{path}/bin:")));
    assert!(
        env["DBUS_SESSION_BUS_ADDRESS"] == bus.address
            || matches!(env["DBUS_SESSION_BUS_ADDRESS"].as_str(), "made up" | "unix:path=/made-up/bus")
    );
    for key in ["DATA", "CONFIG", "STATE", "CACHE"] {
        env.insert(format!("XDG_{key}_HOME"), format!("{path}/{key}"));
    }
    command.args(["-c", script, "sh"]).arg(self::program()).env_clear().envs(env).current_dir(folder);
    if program["refused"] == true {
        #[cfg(target_os = "linux")]
        refuse_death_signal(&mut command);
    }
    command.stdin(Stdio::piped()).stdout(file("stdout")).stderr(errors).spawn().unwrap()
}

/// The system refuses `prctl(PR_SET_PDEATHSIG)` with EPERM, as the seccomp filter of a container can. The tray gets the filter from the shell.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn refuse_death_signal(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    use libc::{BPF_JUMP, BPF_STMT};

    let load = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    let is_equal = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    let give = (libc::BPF_RET | libc::BPF_K) as u16;
    // The offsets of `seccomp_data`: 0 is the number of the call, and 16 its first argument. These functions only fill a struct.
    let mut filter = unsafe {
        [
            BPF_STMT(load, 0),
            BPF_JUMP(is_equal, libc::SYS_prctl as u32, 0, 3),
            BPF_STMT(load, if cfg!(target_endian = "big") { 20 } else { 16 }),
            BPF_JUMP(is_equal, libc::PR_SET_PDEATHSIG as u32, 0, 1),
            BPF_STMT(give, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
            BPF_STMT(give, libc::SECCOMP_RET_ALLOW),
        ]
    };
    let install = move || {
        let program = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_mut_ptr() };
        // The standard library has no form of these calls. The filter lives until they return, and the system copies it.
        let is_installed = unsafe {
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
                && libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &raw const program) == 0
        };
        if is_installed { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    };
    // Between fork and exec, it makes only two system calls.
    unsafe { command.pre_exec(install) };
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        for process in [Some(&mut self.tray), self.other_engine.as_mut()].into_iter().flatten() {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

fn isolated(name: &str, folder: &Path) -> Command {
    let mut command = Command::new(name);
    command
        .env_clear()
        .env("HOME", folder)
        .env("XDG_RUNTIME_DIR", folder)
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/bus", folder.display()));
    command
}
