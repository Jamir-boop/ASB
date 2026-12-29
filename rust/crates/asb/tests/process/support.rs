//! A made-up package with the real `asb`, a made-up `systemctl`, tray, board, and kitty (`fixtures/engine-process-fake.sh`), and a temporary home.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _, symlink};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread::{JoinHandle, sleep};
use std::time::{Duration, Instant};

use asb::instance::{InstanceReply, RequestOptions, ServiceRuntime, read_service_runtime, request_instance};
use asb_core::folder::read_dir_sorted;
use asb_core::js;
use asb_core::platform::{Env, Platform};
use asb_core::process::start;
use tempfile::TempDir;

pub const GOOD_PROBE: &str = r#"{"gtk":[4,18,6],"adw":[1,7,6],"glib":[2,84,4],"trayHost":true}"#;
const FAKE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/engine-process-fake.sh");
const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

/// Waits for something that another program does.
pub fn wait_for<T>(name: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < end, "it did not come: {name}");
        sleep(Duration::from_millis(10));
    }
}

pub fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port()
}

/// One request with these header lines: the status, the head, and the body. HTTP/1.0 has no chunks.
pub fn http(port: u16, method: &str, route: &str, headers: &[&str], body: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let headers: String = headers.iter().map(|line| format!("{line}\r\n")).collect();
    let length = body.len();
    let head = format!("{method} {route} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n");
    write!(stream, "{head}{headers}Content-Length: {length}\r\n\r\n{body}").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), format!("{head}\r\n"), body.to_owned())
}

pub fn signal(pid: u32, signal: rustix::process::Signal) {
    let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
    rustix::process::kill_process(pid, signal).unwrap();
}

pub struct World {
    folder: TempDir,
    pub port: u16,
    pub env: Env,
}

impl World {
    pub fn new() -> Self {
        // Below `target`, because `asb` is a hard link: a copy could be busy when another test starts a program.
        let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let root = folder.path();
        for name in ["pkg/bin", "pkg/scripts", "bin"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        fs::DirBuilder::new().recursive(true).mode(0o700).create(root.join("h/run")).unwrap();
        fs::set_permissions(root.join("h"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::hard_link(env!("CARGO_BIN_EXE_asb"), root.join("pkg/bin/asb")).unwrap();
        symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../scripts/asb"), root.join("launcher")).unwrap();
        fs::copy(root.join("launcher"), root.join("pkg/scripts/asb")).unwrap();
        for name in ["pkg/bin/asb-tray", "pkg/bin/asb-board", "bin/systemctl", "bin/kitty", "bin/claude"] {
            symlink(FAKE, root.join(name)).unwrap();
        }
        for name in ["assets", "package.json", "bridge"] {
            symlink(format!("{REPOSITORY}/{name}"), root.join("pkg").join(name)).unwrap();
        }
        let port = free_port();
        let path = |name: &str| root.join(name).to_str().unwrap().to_owned();
        let env = [
            ("HOME", path("h")),
            ("PATH", format!("{}:/usr/bin:/bin", path("bin"))),
            ("XDG_RUNTIME_DIR", path("h/run")),
            ("XDG_CONFIG_HOME", path("h/config")),
            ("XDG_STATE_HOME", path("h/state")),
            ("XDG_CACHE_HOME", path("h/cache")),
            ("XDG_DATA_HOME", path("h/data")),
            ("CLAUDE_CONFIG_DIR", path("h/claude")),
            ("PORT", port.to_string()),
            ("FAKE_LOG", path("fake.log")),
            ("FAKE_PROBE", GOOD_PROBE.to_owned()),
            ("TZ", "UTC".to_owned()),
            ("LANG", "C".to_owned()),
        ];
        let env = env.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
        Self { folder, port, env }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    pub fn home(&self) -> PathBuf {
        self.path("h")
    }

    pub fn set(&mut self, values: &[(&str, &str)]) {
        self.env.extend(values.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
    }

    /// The lines of the made-up programs.
    pub fn log(&self) -> String {
        fs::read_to_string(self.path("fake.log")).unwrap_or_default()
    }

    /// `<package>/scripts/asb <args>`
    pub fn launch(&self, args: &[&str]) -> Program {
        let mut command = Command::new(self.path("pkg/scripts/asb"));
        command.args(args);
        self.start(&mut command, &Env::new(), "")
    }

    pub fn start(&self, command: &mut Command, env: &Env, stdin: &str) -> Program {
        command.env_clear().envs(&self.env).envs(env).current_dir(self.home());
        let input = self.path("stdin");
        fs::write(&input, stdin).unwrap();
        Program::start(command.stdin(fs::File::open(input).unwrap()))
    }

    /// An engine that serves: it printed its line.
    pub fn engine(&self) -> Program {
        let engine = self.launch(&["engine", "run"]);
        engine.wait_for_stdout("ASB service: ");
        engine
    }

    pub fn record(&self) -> Option<ServiceRuntime> {
        read_service_runtime(&self.env, Platform::Linux, self.home().to_str().unwrap())
    }

    pub fn request(&self, route: &str, body: Option<&str>) -> Option<InstanceReply> {
        let options = RequestOptions {
            method: if body.is_some() { "POST" } else { "GET" },
            body: body.map(|body| js::parse_lossless(body).unwrap()),
            timeout: Duration::from_secs(30),
            max_bytes: 16 << 20,
            ..RequestOptions::default()
        };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        let record = self.record().unwrap();
        local.block_on(&runtime, request_instance(&record, route, options)).ok()
    }

    /// Each file below the home with its mode, sorted by its path.
    pub fn files(&self) -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        list(&self.home(), "", &mut files);
        files
    }
}

fn list(home: &Path, folder: &str, files: &mut BTreeMap<String, String>) {
    for name in read_dir_sorted(home.join(folder)).unwrap() {
        let file = if folder.is_empty() { name } else { format!("{folder}/{name}") };
        // A file can go away: another program still runs.
        let Ok(info) = fs::symlink_metadata(home.join(&file)) else { continue };
        let mode = if info.is_symlink() { "link".into() } else { format!("{:o}", info.permissions().mode() & 0o7777) };
        if info.is_dir() {
            list(home, &file, files);
        }
        files.insert(file, mode);
    }
}

/// A program that runs, with its output in files of its own.
pub struct Program {
    pub pid: u32,
    /// It waits at once: a program that ended must not look alive to `asb engine stop`.
    waiter: Option<JoinHandle<ExitStatus>>,
    output: [Output; 2],
}

struct Output {
    text: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
}

impl Output {
    fn of(mut pipe: impl std::io::Read + Send + 'static) -> Self {
        let text: std::sync::Arc<std::sync::Mutex<Vec<u8>>> = std::sync::Arc::default();
        let own = text.clone();
        let reader = std::thread::spawn(move || {
            let mut chunk = [0; 4096];
            while let Ok(count @ 1..) = pipe.read(&mut chunk) {
                own.lock().unwrap().extend_from_slice(&chunk[..count]);
            }
        });
        Self { text, reader: Some(reader) }
    }

    fn text(&self) -> String {
        String::from_utf8(self.text.lock().unwrap().clone()).unwrap()
    }
}

/// How a program ended.
#[derive(Debug, PartialEq, Eq)]
pub struct End {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Program {
    pub fn start(command: &mut Command) -> Self {
        // `start` of ASB: a start by std could keep the pipes of another test open.
        let mut child = start(command.stdout(Stdio::piped()).stderr(Stdio::piped())).unwrap();
        let output = [Output::of(child.stdout.take().unwrap()), Output::of(child.stderr.take().unwrap())];
        Self { pid: child.id(), waiter: Some(std::thread::spawn(move || child.wait().unwrap())), output }
    }

    pub fn stdout(&self) -> String {
        self.output[0].text()
    }

    pub fn stderr(&self) -> String {
        self.output[1].text()
    }

    pub fn wait_for_stdout(&self, text: &str) {
        wait_for(text, || self.stdout().contains(text).then_some(()));
    }

    pub fn wait_for_stderr(&self, text: &str) {
        wait_for(text, || self.stderr().contains(text).then_some(()));
    }

    pub fn end(mut self) -> End {
        wait_for("the end of a program", || self.waiter.as_ref()?.is_finished().then_some(()));
        let status = self.waiter.take().unwrap().join().unwrap();
        for output in &mut self.output {
            output.reader.take().unwrap().join().unwrap();
        }
        End { code: status.code(), signal: status.signal(), stdout: self.stdout(), stderr: self.stderr() }
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        if self.waiter.as_ref().is_some_and(|waiter| !waiter.is_finished()) {
            signal(self.pid, rustix::process::Signal::KILL);
        }
    }
}
