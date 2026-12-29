//! `asb connector`: the tests of `test/asb-connector.test.mjs`, `test/connector-events.test.mjs`, and `test/connector-tunnel.test.mjs`, and the comparison
//! with 1.26.0 (`oracle.rs`). No program starts, and no request leaves this PC: the gateway, the callback, and Tailscale are made up.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use asb_core::connector::{Field, LockWait, queue_inbox_message};
use asb_core::js::{self, Lossless};
use asb_core::platform::{Env, Platform};
use asb_engine::connector::cli::{MainIo, main};
use asb_engine::connector::{
    Connector, ConnectorOptions, EventsOptions, ExecError, ExecOutput, GatewayError, GatewayReply, Timers,
    UsageOptions, serve,
};
use asb_engine::http::Server;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

use crate::http::{local, str};
use crate::support::{env, short_folder};

mod commands;
mod events;
mod oracle;
mod tools;
mod tunnel;

const LIMIT: Duration = Duration::from_secs(10);

/// Runs `work` with an end: a test that waits for something that never comes fails.
fn limited<T>(work: impl Future<Output = T>) -> T {
    local(async { tokio::time::timeout(LIMIT, work).await.expect("the test did not end in 10 s") })
}

/// A path below `home` as the Linux form of the commands makes it, on Windows too.
fn at(home: &str, part: &str) -> String {
    format!("{home}/{part}")
}

/// `repeat(43)` of a letter in upper case, the URL secret of `entry`.
fn secret(letter: &str) -> String {
    letter.to_uppercase().repeat(43)
}

fn entry(letter: &str, extra: Value) -> Value {
    let mut value = json!({ "deviceId": letter.repeat(12), "token": letter.repeat(43), "secret": secret(letter), "message": true,
        "addresses": ["127.0.0.1"], "gatewayPort": 1048, "fingerprint": letter.repeat(64) });
    value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    value
}

fn config(connectors: Value) -> Value {
    json!({ "schema": 2, "port": 1048, "connectors": connectors })
}

/// Three paired accounts with made-up secrets and tokens.
fn three_accounts() -> Value {
    config(
        json!({ "work": entry("c", json!({ "app": "chatgpt", "title": "GPT work" })), "default": entry("a", json!({})),
        "home": entry("b", json!({ "app": "other", "title": "Home bot" })) }),
    )
}

fn lossless(value: &Value) -> Lossless {
    js::parse_lossless(&js::stringify(value)).unwrap()
}

fn read_json(file: impl AsRef<Path>) -> Value {
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// `fakeTimers`: they run only by `fire`.
#[derive(Clone, Default)]
struct FakeTimers {
    last_id: Rc<Cell<u64>>,
    pending: Rc<RefCell<Vec<FakeTimer>>>,
}

struct FakeTimer {
    id: u64,
    ms: f64,
    run: Box<dyn FnOnce()>,
}

impl FakeTimers {
    fn timers(&self) -> Timers {
        let (last_id, pending, cleared) = (self.last_id.clone(), self.pending.clone(), self.pending.clone());
        Timers {
            later: Rc::new(move |ms, run| {
                let id = last_id.get() + 1;
                last_id.set(id);
                pending.borrow_mut().push(FakeTimer { id, ms, run });
                id
            }),
            clear: Rc::new(move |id| cleared.borrow_mut().retain(|timer| timer.id != id)),
        }
    }

    fn count(&self, ms: f64) -> usize {
        self.pending.borrow().iter().filter(|timer| timer.ms == ms).count()
    }

    /// Runs the first timer of this time, once it is there.
    async fn fire(&self, ms: f64) {
        until(|| self.count(ms) > 0).await;
        let timer = {
            let mut pending = self.pending.borrow_mut();
            let index = pending.iter().position(|timer| timer.ms == ms).unwrap();
            pending.remove(index)
        };
        (timer.run)();
    }
}

async fn until(mut is_done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if is_done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the wait ended without the expected state");
}

/// Time for a task that must not do anything.
async fn quiet() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// The status and the body, or the text of an error and `sent`.
type Answer = Result<(u16, Option<Lossless>), (&'static str, bool)>;

fn ok(body: Value) -> Answer {
    reply(200, body)
}

fn reply(status: u16, body: Value) -> Answer {
    Ok((status, Some(lossless(&body))))
}

type Gateway = Rc<dyn Fn(&str) -> Answer>;

/// One request to the made-up gateway: the token, the route, the method, and the JSON text of the body.
type Asked = (String, String, &'static str, Option<String>);

/// A connector with a made-up gateway, clock, and timers.
struct World {
    folder: TempDir,
    config: Rc<RefCell<Value>>,
    now: Rc<Cell<f64>>,
    timers: FakeTimers,
    asked: Rc<RefCell<Vec<Asked>>>,
    answer: Rc<RefCell<Gateway>>,
    /// False when the timer of the counts, which has the time of a first retry, would disturb a test.
    counts_usage: bool,
    usage_errors: Rc<Cell<usize>>,
}

impl World {
    fn new(config: Value) -> Self {
        Self {
            folder: short_folder(),
            config: Rc::new(RefCell::new(config)),
            now: Rc::default(),
            timers: FakeTimers::default(),
            asked: Rc::default(),
            answer: Rc::new(RefCell::new(Rc::new(|_: &str| ok(json!({ "threads": [] }))))),
            counts_usage: true,
            usage_errors: Rc::default(),
        }
    }

    fn answer(&self, answer: impl Fn(&str) -> Answer + 'static) {
        self.answer.replace(Rc::new(answer));
    }

    fn inbox(&self) -> PathBuf {
        self.folder.path().join("inbox")
    }

    fn usage(&self) -> PathBuf {
        self.folder.path().join("usage.json")
    }

    /// Leaves a message in an inbox, as `asb connector send` does.
    fn queue(&self, label: &str, from: &str, text: &str) {
        let wait = LockWait::blocking(2_000.0);
        queue_inbox_message(&self.inbox(), label, Some(Field::Text(from)), Field::Text(text), self.now.get(), wait)
            .unwrap();
    }

    async fn serve(&self, events: Option<EventsOptions>) -> Service {
        let (config, now, asked, answer) =
            (self.config.clone(), self.now.clone(), self.asked.clone(), self.answer.clone());
        let errors = self.usage_errors.clone();
        let options = ConnectorOptions {
            version: "1.2.3".into(),
            inbox_dir: self.inbox(),
            now: Rc::new(move || now.get()),
            timers: self.timers.timers(),
            request: Rc::new(move |gateway, route, call| {
                let body = call.body.map(|body| js::stringify_lossless(&body));
                asked.borrow_mut().push((gateway.token, route.clone(), call.method, body));
                let answer = answer.borrow().clone();
                let reply = answer(&route)
                    .map(|(status, body)| GatewayReply { status, body })
                    .map_err(|(message, sent)| GatewayError { message: message.into(), code: String::new(), sent });
                Box::pin(async { reply })
            }),
            current: Rc::new(move || {
                let config = lossless(&config.borrow());
                Box::pin(async { Some(config) })
            }),
            events,
            usage: self
                .counts_usage
                .then(|| UsageOptions { file: self.usage(), on_error: Rc::new(move || errors.set(errors.get() + 1)) }),
        };
        let (server, connector) = serve(options, 0).await.unwrap();
        Service { port: server.address().port(), server, connector }
    }
}

struct Service {
    port: u16,
    server: Server,
    connector: Connector,
}

impl Service {
    async fn post(&self, letter: &str, headers: &[(&str, &str)], body: &str) -> Reply {
        request(self.port, "POST", &format!("/mcp/{}", secret(letter)), headers, body).await
    }

    async fn rpc(&self, letter: &str, method: &str, params: Value) -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        self.post(letter, &[], &js::stringify(&body)).await.json()
    }

    /// The text of a tool result, and whether it is an error.
    async fn tool(&self, letter: &str, name: &str, arguments: Value) -> (bool, String) {
        let reply = self.rpc(letter, "tools/call", json!({ "name": name, "arguments": arguments })).await;
        let result = &reply["result"];
        (result["isError"].as_bool().unwrap(), str(&result["content"][0]["text"]).into())
    }

    /// The end that `run` gives its server.
    async fn close(&self) {
        self.server.close_all_connections();
        self.server.close().await;
        self.connector.close().await;
    }
}

struct Reply {
    status: u16,
    /// All bytes, as text.
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        let (head, body) = self.text.split_once("\r\n\r\n").unwrap();
        let body = if head.contains("Transfer-Encoding: chunked") {
            body.split_once("\r\n").unwrap().1.rsplit_once("\r\n0\r\n").unwrap().0
        } else {
            body
        };
        js::parse(body).unwrap()
    }
}

/// One request as `make-connector.mjs` writes it, and all bytes of the reply.
async fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Reply {
    let mut head = format!("{method} {path} HTTP/1.1\r\nhost: asb\r\nconnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    // The server can answer and close before it has the whole body.
    let _ = stream.write_all(format!("{head}{body}").as_bytes()).await;
    let mut bytes = Vec::new();
    let _ = stream.read_to_end(&mut bytes).await;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let status = text.split(' ').nth(1).and_then(|status| status.parse().ok()).unwrap_or(0);
    Reply { status, text }
}

type ExecResult = Result<ExecOutput, ExecError>;

fn no_program(_: &str, _: &[&str], _: u64) -> ExecResult {
    Err(ExecError { message: "x".into(), code: Some("ENOENT".into()), stdout: String::new(), stderr: String::new() })
}

/// The lines that a command printed.
#[derive(Clone, Default)]
struct Lines(Rc<RefCell<Vec<String>>>);

impl Lines {
    fn push(&self, line: String) {
        self.0.borrow_mut().push(line);
    }

    fn all(&self) -> Vec<String> {
        self.0.borrow().clone()
    }
}

/// `main` with made-up programs.
struct Cli {
    env: Env,
    home: String,
    out: Lines,
    err: Lines,
}

impl Cli {
    fn new(home: &str) -> Self {
        let env = env(&[
            ("HOME", home),
            ("PATH", home),
            ("XDG_CONFIG_HOME", &format!("{home}/config")),
            ("XDG_STATE_HOME", &format!("{home}/state")),
            ("XDG_RUNTIME_DIR", &format!("{home}/runtime")),
        ]);
        Self { env, home: home.into(), out: Lines::default(), err: Lines::default() }
    }

    fn write_config(&self, value: &Value) {
        std::fs::create_dir_all(at(&self.home, "config/asb")).unwrap();
        std::fs::write(self.config_file(), js::stringify(value)).unwrap();
    }

    fn config_file(&self) -> String {
        at(&self.home, "config/asb/connector.json")
    }

    async fn run(&self, args: &[&str]) -> i32 {
        self.run_with(args, &[], None).await
    }

    async fn run_with(&self, args: &[&str], stdin: &[u8], stop: Option<oneshot::Receiver<()>>) -> i32 {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let err = self.err.clone();
        let mut io = MainIo {
            env: &self.env,
            platform: Platform::Linux,
            home: &self.home,
            print: &mut |line| self.out.push(line),
            print_error: Rc::new(move |line| err.push(line)),
            exec: Some(&no_program),
            os_release: None,
            user: None,
            stdin: &|| Ok(stdin.to_vec()),
            local_check_ms: 300,
            stop,
        };
        main(&args, &mut io).await
    }
}
