//! `asb agent` as a real program with a made-up home and a made-up engine: the ported tests of its engine commands and of its hook installers.
#![cfg(target_os = "linux")]

mod commands;
mod installers;

use std::fs::{self, Permissions};
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

use asb_core::js::{Lossless, now_ms};
use asb_core::platform::{Env, Platform};
use asb_core::safe_file::create_private_dir;
use asb_core::sources::{AppSourceRegistry, RegistryOptions, SourceError, app_sources_revision};
use serde_json::{Value, json};

const PROGRAM: &str = env!("CARGO_BIN_EXE_asb");

/// The exit code, stdout, and stderr of a program.
#[derive(Debug, PartialEq)]
struct Output {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Output {
    fn new(code: i32, stdout: &str, stderr: &str) -> Self {
        Self { code, stdout: stdout.to_owned(), stderr: stderr.to_owned() }
    }

    /// The object of a command with `--json`.
    fn json(&self) -> Value {
        let text = if self.code == 0 { &self.stdout } else { &self.stderr };
        serde_json::from_str(text).unwrap_or_else(|error| panic!("{error}: {self:?}"))
    }

    fn error_code(&self) -> String {
        self.json()["error"]["code"].as_str().unwrap().to_owned()
    }
}

fn run(program: &str, args: &[&str], env: &Env, folder: &Path, stdin: &[u8]) -> Output {
    let mut command = Command::new(program);
    command.args(args).env_clear().envs(env).current_dir(folder);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // The program can end before it read the whole input.
    let _ = child.stdin.take().unwrap().write_all(stdin);
    let output = child.wait_with_output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    Output { code: output.status.code().unwrap(), stdout: text(output.stdout), stderr: text(output.stderr) }
}

fn write_json(file: impl AsRef<Path>, value: &Value) {
    fs::write(file, value.to_string()).unwrap();
}

fn chmod(file: impl AsRef<Path>, mode: u32) {
    fs::set_permissions(file, Permissions::from_mode(mode)).unwrap();
}

struct Asked {
    method: String,
    route: String,
    /// The `If-Match` header.
    revision: Option<String>,
    body: Value,
}

impl Asked {
    fn is_post(&self, route: &str) -> bool {
        self.method == "POST" && self.route == route
    }
}

/// The made-up engine, with the real registry of the app sources.
struct Engine {
    mode: &'static str,
    registry: AppSourceRegistry,
    /// The UI reports of the open boards.
    clients: Mutex<Vec<Value>>,
    /// Each POST request.
    posts: Mutex<Vec<Asked>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

impl Engine {
    fn revision(&self) -> String {
        app_sources_revision(&self.registry.read())
    }

    /// One open board with this change of its report.
    fn report_ui(&self, change: Value) {
        let revision = self.revision();
        let mut client = json!({ "clientId": "11111111-1111-4111-8111-111111111111", "sourcesRevision": revision,
            "profilesRevision": revision, "profilesVisible": true, "dirty": false, "reportedAtMs": now_ms() });
        client.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        *lock(&self.clients) = vec![client];
    }

    fn source(&self, id: &str) -> Value {
        let source = self.registry.read().into_iter().find(|source| source.id() == id);
        source.map_or(Value::Null, |source| source.to_json().to_value())
    }

    /// Changes a source as another client does.
    fn change(&self, id: &str, key: &str, value: Value) {
        let mut source = self.source(id);
        source.as_object_mut().unwrap().shift_remove("builtin");
        source[key] = value;
        self.registry.update(&source.into(), None).unwrap();
    }

    fn sources(&self) -> Value {
        self.registry.report(&[], &[]).to_value()
    }

    fn saved(&self, result: Result<String, SourceError>) -> (u16, Value) {
        match result {
            Ok(revision) => {
                let mut reply = self.sources();
                reply["savedRevision"] = revision.into();
                (200, reply)
            }
            Err(error) => (error.status_code().unwrap(), json!({ "error": error.to_string() })),
        }
    }

    /// The reply of the real engine to the routes of `status`, `sources`, and `peers`.
    fn reply(&self, asked: &Asked) -> (u16, Value) {
        let revision = asked.revision.as_deref().map(|revision| revision.trim_matches('"'));
        let words: Vec<_> = asked.route.split('/').skip(1).collect();
        match (&*asked.method, &words[..]) {
            ("GET", ["api", "agent", "status"]) => {
                let revision = self.revision();
                let ui = json!({ "clients": *lock(&self.clients) });
                let status = json!({ "apiVersion": 1, "pid": std::process::id(), "mode": self.mode, "appVersion": "1.26.0", "rootDir": "/opt/asb",
                    "sourcesPath": self.registry.config_path(), "sourcesRevision": revision, "backendRevision": revision, "ui": ui });
                (200, status)
            }
            ("GET", ["api", "sources"]) => (200, self.sources()),
            ("POST", ["api", "sources"]) => {
                self.saved(self.registry.update(&Lossless::from(asked.body["source"].clone()), revision))
            }
            ("POST", ["api", "sources", id, "remove"]) => self.saved(self.registry.remove(id, revision)),
            _ => (404, json!({ "error": "Not found" })),
        }
    }
}

type Handler = Box<dyn Fn(&Engine, &Asked) -> (u16, Value) + Send + Sync>;

struct Home {
    temp: tempfile::TempDir,
    engine: Arc<Engine>,
    env: Env,
    /// The runtime file of the engine.
    runtime: Value,
}

impl Home {
    fn new(mode: &'static str) -> Self {
        Self::with(mode, Box::new(Engine::reply))
    }

    fn with(mode: &'static str, handler: Handler) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = |name: &str| temp.path().join(name).to_str().unwrap().to_owned();
        let env =
            [("XDG_CONFIG_HOME", path("config")), ("XDG_STATE_HOME", path("state")), ("XDG_RUNTIME_DIR", path("run"))];
        let mut env: Env = env.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
        env.insert("HOME".into(), temp.path().to_str().unwrap().into());
        env.insert("PATH".into(), "/usr/bin:/bin".into());
        let options =
            RegistryOptions { discover_personal: false, ..RegistryOptions::new(&env["HOME"], &env, Platform::Linux) };
        let registry = AppSourceRegistry::new(&options).unwrap();
        let engine = Arc::new(Engine { mode, registry, clients: Mutex::default(), posts: Mutex::default() });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let runtime = json!({ "schema": 1, "pid": std::process::id(), "port": listener.local_addr().unwrap().port(), "sourceToken": token() });
        let (served, handler) = (engine.clone(), Arc::new(handler));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (engine, handler) = (served.clone(), handler.clone());
                std::thread::spawn(move || serve(stream.unwrap(), &engine, &handler));
            }
        });
        let home = Self { temp, engine, env, runtime };
        create_private_dir(home.path("run/asb")).unwrap();
        home.write_runtime(&home.runtime.to_string());
        home.write("profile/x", "");
        home.write("bin/chatgpt-test", "#!/bin/sh\nexit 0\n");
        chmod(home.path("bin/chatgpt-test"), 0o755);
        home
    }

    fn write_runtime(&self, text: &str) {
        self.write("run/asb/service.json", text);
        chmod(self.path("run/asb/service.json"), 0o600);
    }

    fn path(&self, name: &str) -> String {
        self.temp.path().join(name).to_str().unwrap().to_owned()
    }

    fn write(&self, name: &str, text: &str) -> String {
        let file = self.path(name);
        fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
        file
    }

    /// The path of a new input file with this value.
    fn input(&self, value: &Value) -> String {
        self.write("source.json", &value.to_string())
    }

    fn run_with(&self, args: &[&str], change: &[(&str, &str)], stdin: &[u8]) -> Output {
        let mut env = self.env.clone();
        env.extend(change.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
        let output = run(PROGRAM, &[&["agent"], args].concat(), &env, self.temp.path(), stdin);
        assert!(!format!("{output:?}").contains(&token()), "The source token must stay private.");
        output
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &[], b"")
    }

    /// The object of a command with `--json` that ends with this code.
    fn json(&self, code: i32, args: &[&str]) -> Value {
        let output = self.run(&[args, &["--json"]].concat());
        assert_eq!(output.code, code, "{args:?} {output:?}");
        output.json()
    }

    fn post_count(&self) -> usize {
        lock(&self.engine.posts).len()
    }
}

fn token() -> String {
    "a".repeat(64)
}

fn serve(mut stream: TcpStream, engine: &Engine, handler: &Handler) {
    let mut bytes = Vec::new();
    let mut chunk = [0; 64 * 1024];
    let (head, body) = loop {
        let size = stream.read(&mut chunk).unwrap();
        assert_ne!(size, 0);
        bytes.extend_from_slice(&chunk[..size]);
        let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") else { continue };
        let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
        if bytes.len() >= end + 4 + header(&head, "content-length").map_or(0, |length| length.parse().unwrap()) {
            break (head, bytes[end + 4..].to_vec());
        }
    };
    let mut line = head.split(' ');
    let asked = Asked {
        method: line.next().unwrap().to_owned(),
        route: line.next().unwrap().to_owned(),
        revision: header(&head, "if-match"),
        body: if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap() },
    };
    let (status, reply) = if header(&head, "x-asb-source-token") == Some(token()) {
        handler(engine, &asked)
    } else {
        (403, json!({ "error": "Forbidden" }))
    };
    if asked.method == "POST" {
        lock(&engine.posts).push(asked);
    }
    let reply = reply.to_string();
    let _ =
        write!(stream, "HTTP/1.1 {status} OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}", reply.len());
}

fn header(head: &str, name: &str) -> Option<String> {
    let mut fields = head.lines().filter_map(|line| line.split_once(':'));
    fields.find(|(field, _)| field.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim().to_owned())
}
