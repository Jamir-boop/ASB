//! The routes of the server: the comparison with 1.26.0 (`oracle.rs`) and the tests of the baseline that need no other part. Every service of
//! the engine is made up. The clock and the time of tokio are made up too; the sockets are real ones on 127.0.0.1.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use asb_core::js::{self, Lossless};
use asb_core::opener::OpenError;
use asb_core::platform::Platform;
use asb_core::reader::LoadError;
use asb_core::row::{Row, WakeLaunch, key};
use asb_core::sources::ProviderEntry;
use asb_engine::board::{Board, SessionMessage};
use asb_engine::http::gunzip;
use asb_engine::open::Opened;
use asb_engine::questions::RequestStore;
use asb_engine::server::{AsbServer, ServerOptions};
use asb_engine::snapshot::{Invalidation, Raise, SnapshotOptions};
use asb_engine::usage::Clock;
use asb_engine::watchers::SystemWatch;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpStream;
use tokio::task::{JoinHandle, spawn_local, yield_now};

use crate::http::{compare, str};
use crate::support::{at, env, short_folder};

use services::{Fakes, Services};

mod actions;
mod activity;
mod agent;
mod answers;
mod chats;
mod dashboard;
mod member_messages;
mod messages;
mod oracle;
mod panel;
mod phone;
mod questions;
mod services;
mod settings;
mod uploads;
mod windows;

/// 2026-10-07T22:30:00Z
const NOW: i64 = 1_791_412_200_000;
const TOKEN: &str = "window-token";
/// No call and no event.
const NONE: [Value; 0] = [];
const NO_ROUTE: &str = "Route is not available in ASB.";

/// Runs a test with made-up tokio time: a sleep takes no real time.
fn run<T>(test: impl Future<Output = T>) -> T {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    let runtime = builder.enable_all().start_paused(true).build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(test))
}

/// Lets the other tasks go on until they wait. The time stands still.
async fn settle() {
    for _ in 0..40 {
        yield_now().await;
    }
}

/// Waits for something of the system, for example a socket or a file. The made-up time stands still.
async fn until(what: &str, is_done: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < Duration::from_secs(20), "no {what}");
        yield_now().await;
    }
}

/// `settle` for work with files that shows no end.
async fn settle_files() {
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(1));
        settle().await;
    }
}

/// Each timer of the next second. The clock stands still, so no list gets old.
async fn tick() {
    settle().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    settle().await;
}

/// The clock of the engine. The timers have the time of tokio.
#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl TestClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }

    fn add(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::Relaxed);
    }

    fn clock(&self) -> Clock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}

pub(crate) fn row(fields: &Value) -> Row {
    let mut row = Row { fields: fields.as_object().unwrap().clone(), ..Row::default() };
    let Some(hidden) = row.fields.shift_remove("hidden") else { return row };
    let to = &mut row.hidden;
    to.question_text = hidden["questionText"].as_str().map(str::to_owned);
    to.next_step = hidden.get("nextStep").map(|card| card.clone().into());
    to.real_question = hidden["realQuestion"] == true;
    to.shared_cli = hidden["sharedCli"] == true;
    to.cli_session_ids =
        hidden["cliSessionIds"].as_array().map(|ids| ids.iter().map(|id| str(id).to_owned()).collect());
    let file = |name: &str| hidden[name].as_str().map(str::to_owned);
    to.source_dir = file("sourceDir");
    to.agy_transcript_path = file("agyTranscriptPath");
    to.pi_session_file = file("piSessionFile");
    to.mcode_history_file = file("mcodeHistoryFile");
    to.wake_launch = hidden["wakeLaunch"]
        .as_array()
        .map(|launch| WakeLaunch { permission_mode: str(&launch[0]).to_owned(), model: str(&launch[1]).to_owned() });
    to.offline_member = hidden["offlineMember"] == true;
    to.member_board_chat = hidden["memberBoardChat"] == true;
    to.member_phone_chat = hidden["memberPhoneChat"] == true;
    to.member_phone_message = hidden["memberPhoneMessage"] == true;
    let requests = hidden["memberRequests"].as_array().cloned().unwrap_or_default();
    to.member_requests = requests.into_iter().map(Lossless::from).collect();
    row
}

/// A board from the JSON of a list. A field that the board always has can be absent. `hidden` of a row has what no JSON of the engine has.
pub(crate) fn board_of(list: &Value, now_ms: i64) -> Board {
    let items = |key: &str| list[key].as_array().cloned().unwrap_or_default();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let provider = |fields: &Value| ProviderEntry {
        id: text(&fields["id"]),
        label: text(&fields["label"]),
        status: "ready",
        provider: fields["provider"].as_str().map(str::to_owned),
        color: fields["color"].as_str().map(str::to_owned),
        message: text(&fields["message"]),
    };
    let message = |fields: &Value| SessionMessage {
        from: text(&fields["from"]),
        to: text(&fields["to"]),
        at_ms: fields["atMs"].as_f64().unwrap(),
    };
    Board {
        generated_at_ms: now_ms as f64,
        providers: items("providers").iter().map(provider).collect(),
        threads: items("threads").iter().map(row).collect(),
        refresh_interval_ms: list["refreshIntervalMs"].as_u64().map_or(5_000, |interval| interval.try_into().unwrap()),
        messages: items("messages").iter().map(message).collect(),
        pinned_order: list.get("pinnedOrder").map(|_| items("pinnedOrder").iter().map(text).collect()),
        persistent_unread: list["persistentUnread"].as_bool(),
        sources_revision: list.get("sourcesRevision").map(|revision| revision.as_str().map(str::to_owned)),
        ..Board::default()
    }
}

/// `"<base64url of the SHA-256>"`
fn tag_of(text: &str) -> String {
    use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
    format!("\"{}\"", BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(text)))
}

/// A reply of the server.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Answer {
    pub(crate) status: u16,
    /// By name in lower case, without `date`.
    headers: BTreeMap<String, String>,
    /// Without the chunks and gzip.
    pub(crate) body: String,
    /// The body as it came, without the chunks.
    sent: Vec<u8>,
}

impl Answer {
    pub(crate) fn json(&self) -> Value {
        js::parse(&self.body).unwrap_or_else(|_| panic!("{self:?}"))
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    /// The status and the text of the error.
    pub(crate) fn error(&self) -> (u16, String) {
        (self.status, str(&self.json()["error"]).to_owned())
    }

    /// The bytes of one reply, to the end of the connection.
    pub(crate) fn read(data: &[u8]) -> Self {
        let end = data.windows(4).position(|part| part == b"\r\n\r\n").expect("a head");
        let head = String::from_utf8(data[..end].to_vec()).unwrap();
        let mut lines = head.split("\r\n");
        let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
        let pair = |line: &str| line.split_once(": ").map(|(name, value)| (name.to_lowercase(), value.to_owned()));
        let mut headers: BTreeMap<String, String> = lines.map(|line| pair(line).unwrap()).collect();
        headers.remove("date");
        let mut rest = &data[end + 4..];
        let mut body = Vec::new();
        if headers.contains_key("transfer-encoding") {
            while let Some(line) = rest.windows(2).position(|part| part == b"\r\n") {
                let size = usize::from_str_radix(std::str::from_utf8(&rest[..line]).unwrap(), 16).unwrap();
                body.extend_from_slice(&rest[line + 2..line + 2 + size]);
                rest = &rest[line + 4 + size..];
            }
        } else {
            body.extend_from_slice(rest);
        }
        let sent = body.clone();
        if headers.get("content-encoding").is_some_and(|coding| coding == "gzip") {
            body = gunzip(&body, usize::MAX).expect("gzip").to_vec();
        }
        Self { status, headers, body: String::from_utf8(body).unwrap(), sent }
    }
}

/// One reader of the events. It leaves when the value goes away.
struct Client {
    /// The status and the headers of the stream.
    head: Answer,
    /// Each event without its `event: `.
    events: Rc<RefCell<Vec<String>>>,
    /// The stream of a window of the board.
    is_window: bool,
    task: JoinHandle<()>,
}

const MARK: &str = "mark";

impl Drop for Client {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Client {
    /// `<event>\ndata: <JSON>` of each event until now, since the last call.
    async fn take(&self, engine: &Engine) -> Vec<String> {
        static LAST_MARK: AtomicU64 = AtomicU64::new(0);
        let number = LAST_MARK.fetch_add(1, Ordering::Relaxed);
        engine.server.snapshot().broadcast(MARK, &json!(number));
        // Each stream gets the mark of each reader. An event of another thread can come right after the mark: it stays for the next call.
        let text = format!("{MARK}\ndata: {number}");
        let place = || self.events.borrow().iter().position(|event| *event == text);
        until("mark", || place().is_some()).await;
        let end = place().unwrap();
        self.events.borrow_mut().drain(..=end).filter(|event| !event.starts_with(MARK)).collect()
    }

    /// The JSON of the events with this name.
    async fn data(&self, engine: &Engine, name: &str) -> Vec<Value> {
        let events = self.take(engine).await;
        let data = events.iter().filter_map(|event| event.strip_prefix(name)?.strip_prefix("\ndata: "));
        data.map(|data| js::parse(data).unwrap()).collect()
    }
}

/// What a test wants of its engine. The default one has the token, no service, and an empty board.
struct Setup {
    token: &'static str,
    is_service: bool,
    /// The names of the services: see `Services::give`.
    has: Vec<String>,
    board: Value,
    /// The first scan waits for `Fakes::release("load")`.
    holds_scan: bool,
}

fn setup(has: &str, threads: Value) -> Setup {
    Setup {
        token: TOKEN,
        is_service: false,
        has: has.split_whitespace().map(str::to_owned).collect(),
        board: json!({ "threads": threads }),
        holds_scan: false,
    }
}

/// A server with made-up services.
struct Engine {
    server: AsbServer,
    port: u16,
    fakes: Rc<Fakes>,
    clock: TestClock,
    folder: TempDir,
    /// The folder of the palette file of a case of the oracle.
    palette: Option<TempDir>,
}

impl Setup {
    async fn start(self) -> Engine {
        self.start_with(|_, _| {}).await
    }

    async fn start_with(self, change: impl FnOnce(&mut SnapshotOptions, &mut ServerOptions)) -> Engine {
        let clock = TestClock(Arc::new(AtomicI64::new(NOW)));
        let fakes = Rc::new(Fakes::new(clock.clone(), self.board));
        if self.holds_scan {
            fakes.hold("load");
        }
        let services = Services(fakes.clone());
        let folder = short_folder();
        let env = env(&[
            ("HOME", &at(&folder, "")),
            ("XDG_CONFIG_HOME", &at(&folder, "config")),
            ("XDG_STATE_HOME", &at(&folder, "state")),
        ]);
        let load = services.clone();
        let watch = Rc::<SystemWatch>::default();
        let mut snapshot = SnapshotOptions::new(&env, watch, clock.clock(), Rc::new(move |_| load.board()));
        snapshot.is_service = self.is_service;
        // The value of the engine.
        snapshot.debounce_ms = 250.0;
        let mut options = ServerOptions::new(&env, Platform::Linux, &at(&folder, "home"));
        options.source_token = self.token.to_owned();
        services.give(&self.has, &folder, &mut snapshot, &mut options);
        change(&mut snapshot, &mut options);
        let server = AsbServer::new(snapshot, options);
        let port = server.listen(0).await.unwrap().port();
        Engine { server, port, fakes, clock, folder, palette: None }
    }
}

type Headers<'a> = &'a [(&'a str, &'a str)];

impl Engine {
    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Sends exactly this text on a new connection.
    async fn connect(&self, text: &[u8]) -> TcpStream {
        // The kernel takes the connection at once.
        let stream = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_nonblocking(true).unwrap();
        let stream = TcpStream::from_std(stream).unwrap();
        let mut left = text;
        while !left.is_empty() {
            match stream.try_write(left) {
                Ok(count) => left = &left[count..],
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => yield_now().await,
                // The server can end the connection before the end of a body that is too large.
                Err(_) => break,
            }
        }
        stream
    }

    /// One request with exactly these headers on its own connection.
    async fn send(&self, method: &str, path: &str, headers: Headers<'_>, body: Option<&str>) -> Answer {
        let mut head = format!("{method} {path} HTTP/1.1\r\n");
        for (name, value) in headers {
            write!(head, "{name}: {value}\r\n").unwrap();
        }
        if let Some(body) = body {
            write!(head, "content-length: {}\r\n", body.len()).unwrap();
        }
        let text = [head.as_bytes(), b"connection: close\r\n\r\n", body.unwrap_or_default().as_bytes()].concat();
        let stream = self.connect(&text).await;
        Self::reply_on(&stream).await
    }

    /// The reply on a connection, to its end.
    async fn reply_on(stream: &TcpStream) -> Answer {
        let (mut data, mut buffer) = (Vec::new(), vec![0; 64 * 1024]);
        let start = Instant::now();
        loop {
            match stream.try_read(&mut buffer) {
                Ok(count @ 1..) => data.extend_from_slice(&buffer[..count]),
                // The made-up time must stand still, so the task never waits.
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => yield_now().await,
                _ => break,
            }
            assert!(start.elapsed() < Duration::from_secs(20), "no reply");
        }
        Answer::read(&data)
    }

    /// `send` as a program of ASB does it: with the host, the token, and for a POST the origin. A header here takes the place of one with its name; an
    /// empty one goes away.
    async fn request(&self, method: &str, path: &str, more: Headers<'_>, body: Option<&str>) -> Answer {
        let (host, base) = (format!("127.0.0.1:{}", self.port), self.base());
        let mut headers = vec![("host", &*host), ("x-asb-source-token", TOKEN)];
        if method == "POST" {
            headers.push(("origin", &base));
        }
        headers.retain(|(name, _)| more.iter().all(|(other, _)| other != name));
        headers.extend(more.iter().filter(|(_, value)| !value.is_empty()));
        self.send(method, path, &headers, body).await
    }

    async fn get(&self, path: &str) -> Answer {
        self.request("GET", path, &[], None).await
    }

    async fn get_with(&self, path: &str, headers: Headers<'_>) -> Answer {
        self.request("GET", path, headers, None).await
    }

    async fn post(&self, path: &str, body: &Value) -> Answer {
        self.post_with(path, &js::stringify(body), &[]).await
    }

    async fn post_with(&self, path: &str, body: &str, headers: Headers<'_>) -> Answer {
        self.request("POST", path, headers, Some(body)).await
    }

    /// Reads the events, and waits for the first one. `query` can have the ID of a window.
    async fn events(&self, query: &str) -> Client {
        self.events_with(query, &[]).await
    }

    async fn events_with(&self, query: &str, headers: Headers<'_>) -> Client {
        let mut head = format!("GET /api/events{query} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n", self.port);
        for (name, value) in headers {
            write!(head, "{name}: {value}\r\n").unwrap();
        }
        head.push_str("\r\n");
        let mut stream = self.connect(head.as_bytes()).await;
        let events = Rc::<RefCell<Vec<String>>>::default();
        let list = events.clone();
        let head = Rc::<RefCell<Option<Answer>>>::default();
        let first = head.clone();
        let task = spawn_local(async move {
            let (mut text, mut buffer) = (String::new(), [0; 4096]);
            while let Ok(count @ 1..) = stream.read(&mut buffer).await {
                text.push_str(&String::from_utf8_lossy(&buffer[..count]));
                if first.borrow().is_none() {
                    let Some(end) = text.find("\r\n\r\n") else { continue };
                    first.replace(Some(Answer::read(&text.as_bytes()[..end + 4])));
                }
                // Each write of the server is one chunk: its length, the event, and an empty line.
                while let Some((event, rest)) = text.split_once("\n\n\r\n") {
                    list.borrow_mut().extend(event.split_once("event: ").map(|(_, event)| event.to_owned()));
                    text = rest.to_owned();
                }
            }
        });
        until("first event", || !events.borrow().is_empty()).await;
        let head = head.borrow().clone().unwrap();
        let is_window = events.borrow()[0].contains("\"uiClient\":true");
        Client { head, events, is_window, task }
    }

    /// The reader leaves, and the server sees it. The time stands still.
    async fn leave(&self, client: Client) {
        let snapshot = self.server.snapshot();
        let clients = snapshot.activity().clients;
        drop(client);
        until("end of the client", || snapshot.activity().clients < clients).await;
        settle().await;
    }

    /// The time goes on, and each timer of the snapshot runs at its time.
    async fn time(&self, mut wait_ms: i64) {
        settle().await;
        let next = || self.server.snapshot().activity().timers.into_iter().flatten().min();
        while let Some(left) =
            next().map(|left| i64::try_from(left.as_millis()).unwrap()).filter(|left| *left <= wait_ms)
        {
            // The clock is right before the timer runs.
            self.clock.add(left);
            tokio::time::advance(Duration::from_millis(left.try_into().unwrap())).await;
            settle().await;
            wait_ms -= left;
        }
        self.clock.add(wait_ms);
        tokio::time::advance(Duration::from_millis(wait_ms.try_into().unwrap())).await;
        settle().await;
    }

    /// The calls of the services since the last one, apart from the reads of the board and the revision.
    fn calls(&self) -> Vec<Value> {
        let calls = self.fakes.calls.take().into_iter();
        calls.filter(|call| !["load", "revision"].contains(&str(&call[0]))).collect()
    }

    fn requests(&self) -> &RequestStore {
        self.fakes.requests.get().expect("the service `questions`")
    }

    /// The number of scans until now.
    fn loads(&self) -> usize {
        self.fakes.loads.get()
    }

    fn change_board(&self, change: impl FnOnce(&mut Value)) {
        change(&mut self.fakes.board.borrow_mut());
    }
}
