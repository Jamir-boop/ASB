//! The board in memory, its watches, its events, and the saved last list (part 2C). All data is made up. The clock and the time of tokio are made up too,
//! except in `live_watch.rs`, whose real watches need the real time.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use asb_core::js;
use asb_core::platform::{Env, Platform};
use asb_core::reader::LoadError;
use asb_core::row::{Row, key};
use asb_core::sources::ProviderEntry;
use asb_engine::board::{Board, SessionMessage};
use asb_engine::http::{Reply, Server, ServerSettings};
use asb_engine::load::SourceHint;
use asb_engine::snapshot::{Invalidation, SharedBoard, Snapshot, SnapshotOptions, SourceScans};
use asb_engine::usage::{Clock, LocalFuture};
use asb_engine::watchers::{FileWatch, OnEvent, Watch, WatchEvent, WatchedInfo, WatchedPath};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, spawn_local, yield_now};

mod asb_server;
mod dashboard_saved_list;
mod dashboard_trusted_scans;
mod dashboard_watchers;
mod panics;
// Both tables of `board-snapshot.json` (`runs` and `saved`) have the results of Linux; Windows comes later.
#[cfg(unix)]
mod oracle;
mod switchboard_refresh;
mod world;

/// 2026-10-07T14:00:00Z
const NOW: i64 = 1_791_381_600_000;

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

/// `settle` for a test with files: only when all tasks and blocking jobs wait, the paused time goes on. It takes 1 ms of the paused time.
async fn settle_files() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

/// The clock of the engine. The timers have the time of tokio.
#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl TestClock {
    fn at(ms: i64) -> Self {
        Self(Arc::new(AtomicI64::new(ms)))
    }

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

type Events = Rc<RefCell<Vec<String>>>;

/// Waits for something of the system, for example a socket. The made-up time stands still.
async fn until(what: &str, is_done: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < Duration::from_secs(10), "no {what}");
        yield_now().await;
    }
}

/// The event streams of a snapshot over a real loopback connection.
struct Clients(Server);

/// One reader of the events. It leaves when the value goes away.
struct Client {
    /// Each event without its `event: `, and `end` for the end of the stream.
    events: Events,
    task: JoinHandle<()>,
}

const MARK: &str = "mark\ndata: 0";

impl Clients {
    async fn new(snapshot: &Snapshot, connected: Value) -> Self {
        let (snapshot, connected) = (snapshot.clone(), connected.as_object().unwrap().clone());
        let handler = move |_, response| {
            snapshot.serve_events(response, Reply::new(200), connected.clone(), || {});
            async {}
        };
        let address = "127.0.0.1:0".parse().unwrap();
        Self(Server::listen(address, ServerSettings::LOOPBACK, None, handler).await.unwrap())
    }

    /// Connects, and waits for the first event.
    async fn connect(&self) -> Client {
        // The kernel takes the connection at once.
        let stream = std::net::TcpStream::connect(self.0.address()).unwrap();
        stream.set_nonblocking(true).unwrap();
        let mut stream = TcpStream::from_std(stream).unwrap();
        stream.write_all(b"GET /api/events HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
        let events = Events::default();
        let list = events.clone();
        let task = spawn_local(async move {
            let (mut text, mut buffer) = (String::new(), [0; 4096]);
            loop {
                let count = stream.read(&mut buffer).await.unwrap_or(0);
                text.push_str(&String::from_utf8_lossy(&buffer[..count]));
                // The head, and then each write of the server as one chunk: its length, the event, and an empty line.
                while let Some((event, rest)) = text.split_once("\n\n\r\n") {
                    // The first chunk is only an empty line.
                    list.borrow_mut().extend(event.split_once("event: ").map(|(_, event)| event.to_owned()));
                    text = rest.to_owned();
                }
                // The last chunk: the connection stays open.
                if count == 0 || text == "0\r\n\r\n" {
                    return list.borrow_mut().push("end".to_owned());
                }
            }
        });
        until("first event", || !events.borrow().is_empty()).await;
        Client { events, task }
    }
}

impl Client {
    /// `<event>\ndata: <JSON>` of each event until now, since the last call.
    async fn take(&self, snapshot: &Snapshot) -> Vec<String> {
        snapshot.broadcast("mark", &json!(0));
        let has_mark = || self.events.borrow().last().is_some_and(|event| event == MARK);
        until("mark", || has_mark() || self.task.is_finished()).await;
        let mut events = self.events.take();
        events.retain(|event| event != MARK);
        events
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn row(fields: &Value) -> Row {
    Row { fields: fields.as_object().unwrap().clone(), ..Row::default() }
}

/// A board from the JSON of a list. A field that the board always has can be absent.
fn board_of(list: &Value, now_ms: i64) -> Board {
    let items = |key: &str| list[key].as_array().cloned().unwrap_or_default();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let provider = |fields: &Value| ProviderEntry {
        id: text(&fields["id"]),
        label: text(&fields["label"]),
        status: match fields["status"].as_str() {
            Some("warning") => "warning",
            _ => "ready",
        },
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
