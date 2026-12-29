//! The windows of the board: their reports, their event streams, the event that shows a window, the sound, and the watch of the connector inbox.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use asb_core::connector::{connector_inbox_dir, connector_inbox_summary};
use asb_core::js::{self, Lossless};
use asb_core::machine_group::text_of;
use asb_core::path::{basename, dirname};
use asb_core::references::is_uuid;
use serde_json::{Map, Value, json};
use tokio::task::{JoinSet, spawn_blocking, spawn_local};

use crate::snapshot::Raise;
use crate::watchers::{Watch, WatchEvent};

use super::routes::{Answer, Exchange, status_of};
use super::settings::{bool_of, has_keys, is_revision, is_true};
use super::{Inner, every};

/// The desktop file of the board.
const BOARD_APP: &str = "local.asb.AgentSwitchBoard.desktop";
/// A window counts for this time after its last report or the end of its event stream, and a closed one stays closed.
const WINDOW_MS: i64 = 45_000;
const MAX_WINDOWS: usize = 16;
const INBOX_CHECK: Duration = Duration::from_secs(5);

struct Window {
    id: String,
    /// The last report with its time, in the order of its keys.
    report: Map<String, Value>,
    reported_at_ms: i64,
}

#[derive(Default)]
struct State {
    /// The one that reported last is at the end.
    windows: Vec<Window>,
    /// The closed windows and their times, the oldest first.
    closed: Vec<(String, i64)>,
    /// The number of the open event streams of a window. A window with one needs no repeated report.
    streams: HashMap<String, usize>,
}

#[derive(Default)]
pub(super) struct Windows {
    state: RefCell<State>,
    /// Only while a stream of a window is open.
    inbox: RefCell<Option<Rc<InboxWatch>>>,
}

impl Windows {
    pub fn stop(&self) {
        self.inbox.take();
    }
}

impl State {
    fn expire(&mut self, now_ms: i64) {
        let Self { windows, closed, streams } = self;
        windows.retain(|window| streams.contains_key(&window.id) || now_ms - window.reported_at_ms < WINDOW_MS);
        closed.retain(|(_, closed_at_ms)| now_ms - closed_at_ms < WINDOW_MS);
    }

    fn close(&mut self, id: String, now_ms: i64) {
        self.windows.retain(|window| window.id != id);
        match self.closed.iter_mut().find(|(closed, _)| *closed == id) {
            Some((_, at_ms)) => *at_ms = now_ms,
            None => self.closed.push((id, now_ms)),
        }
        if self.closed.len() > MAX_WINDOWS {
            self.closed.remove(0);
        }
    }

    fn report(&mut self, id: String, report: Map<String, Value>, now_ms: i64) {
        // A report still in flight must not reopen a closed window.
        if self.closed.iter().any(|(closed, _)| *closed == id) {
            return;
        }
        self.windows.retain(|window| window.id != id);
        self.windows.push(Window { id, report, reported_at_ms: now_ms });
        if self.windows.len() > MAX_WINDOWS {
            self.windows.remove(0);
        }
    }

    /// The reports for `status`. An open event stream keeps the last report current: the window reports each change.
    fn reports(&self, now_ms: i64) -> Vec<Value> {
        let report = |window: &Window| {
            let at_ms = if self.streams.contains_key(&window.id) { now_ms } else { window.reported_at_ms };
            let mut report = window.report.clone();
            report.insert("reportedAtMs".to_owned(), at_ms.into());
            Value::Object(report)
        };
        self.windows.iter().map(report).collect()
    }
}

/// The ID of the window and its report; `None` for the report of a closed window.
fn window_report(body: &Lossless) -> Option<(String, Option<Map<String, Value>>)> {
    let id = text_of(body.get("clientId")).filter(|id| is_uuid(id))?;
    if has_keys(body, &["clientId", "closed"], &[]) && is_true(body.get("closed")) {
        return Some((id, None));
    }
    let is_revision = |name: &str| match body.get(name) {
        Some(Lossless::Null) => true,
        value => text_of(value).is_some_and(|revision| is_revision(&revision)),
    };
    let is_report =
        has_keys(body, &["clientId", "dirty", "profilesRevision", "profilesVisible", "sourcesRevision"], &[])
            && is_revision("sourcesRevision")
            && is_revision("profilesRevision")
            && ["profilesVisible", "dirty"].iter().all(|name| bool_of(body.get(name)).is_some());
    let Value::Object(report) = body.to_value() else { return None };
    is_report.then_some((id, Some(report)))
}

impl Inner {
    /// The window that reported last.
    pub(super) fn last_window(&self) -> Option<String> {
        let mut state = self.windows.state.borrow_mut();
        state.expire(self.now());
        state.windows.last().map(|window| window.id.clone())
    }

    pub(super) fn play_board_sound(&self, file: &str) -> bool {
        let Some(id) = self.last_window().filter(|_| !file.is_empty()) else { return false };
        self.snapshot.broadcast("sound", &json!({ "file": file, "clientId": id }));
        true
    }

    /// Shows a window of the board that runs, for the tray, the launcher, and `asb`.
    pub(super) async fn show_window(&self, exchange: &mut Exchange) -> Answer {
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token to open an ASB window.");
        }
        let body = exchange.body_of(1024).await.ok().filter(|body| has_keys(body, &["window"], &[]));
        let window = body.and_then(|body| text_of(body.get("window")));
        let window = window.filter(|name| matches!(name.as_str(), "board" | "messages" | "usage" | "search"));
        let Some(window) = window else { return Answer::error(400, "Invalid window request.") };
        let Some(id) = self.last_window() else { return Answer::json(200, &json!({ "shown": false })) };
        self.snapshot.broadcast("show-window", &json!({ "window": window, "clientId": id }));
        if matches!(window.as_str(), "board" | "search") {
            self.snapshot.raise(Raise::App(BOARD_APP.to_owned()));
        }
        Answer::json(200, &json!({ "shown": true }))
    }

    pub(super) async fn agent_status(&self, exchange: &mut Exchange) -> Answer {
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token for agent access.");
        }
        self.windows.state.borrow_mut().expire(self.now());
        let Ok(revision) = (self.sources_revision)().await else {
            return Answer::error(500, "Cannot read ASB agent state.");
        };
        let board = self.snapshot.cached();
        let board_revision = board.and_then(|board| board.borrow().sources_revision.clone().flatten());
        let windows = self.windows.state.borrow().reports(self.now());
        let options = &self.options;
        Answer::json(
            200,
            &json!({
                "apiVersion": 1,
                "pid": std::process::id(),
                "mode": if self.is_service { "service" } else { "desktop" },
                "appVersion": options.app_version,
                "rootDir": options.root_dir,
                "sourcesPath": options.sources_path,
                "sourcesRevision": revision,
                "backendRevision": board_revision,
                "ui": { "clients": windows },
            }),
        )
    }

    /// The report of a window of the board.
    pub(super) async fn agent_ui(&self, exchange: &mut Exchange) -> Answer {
        const INVALID: &str = "Invalid ASB UI report.";
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token for agent access.");
        }
        self.windows.state.borrow_mut().expire(self.now());
        let body = match exchange.body().await {
            Ok(body) => body,
            Err(error) => {
                let status = status_of(&error);
                return Answer::error(status, if status == 400 { INVALID } else { "Cannot read ASB agent state." });
            }
        };
        let Some((id, report)) = window_report(&body) else { return Answer::error(400, INVALID) };
        let now_ms = self.now();
        let mut state = self.windows.state.borrow_mut();
        match report {
            None => state.close(id, now_ms),
            Some(report) => state.report(id, report, now_ms),
        }
        Answer::json(200, &json!({ "received": true, "reportedAtMs": now_ms }))
    }

    /// `GET /api/events`. `ui` is the ID of the window that holds the stream.
    pub(super) fn events(self: Rc<Self>, exchange: Exchange) {
        let (url, response, head) = exchange.into_stream();
        let window = url.get("ui").filter(|id| is_uuid(id)).map(str::to_owned);
        let mut connected = Map::new();
        if let Some(id) = &window {
            connected.insert("uiClient".to_owned(), true.into());
            self.stream_started(id);
        }
        let server = Rc::downgrade(&self);
        self.snapshot.serve_events(response, head, connected, move || {
            if let (Some(id), Some(server)) = (window, server.upgrade()) {
                server.stream_ended(&id);
            }
        });
    }

    fn stream_started(self: &Rc<Self>, id: &str) {
        let is_first = {
            let streams = &mut self.windows.state.borrow_mut().streams;
            let is_first = streams.is_empty();
            *streams.entry(id.to_owned()).or_default() += 1;
            is_first
        };
        if is_first {
            self.windows.inbox.replace(Some(InboxWatch::start(self)));
        }
    }

    fn stream_ended(&self, id: &str) {
        let is_last = {
            let state = &mut *self.windows.state.borrow_mut();
            let Some(count) = state.streams.get_mut(id) else { return };
            *count -= 1;
            if *count > 0 {
                return;
            }
            state.streams.remove(id);
            // The 45 s rule applies from the end of the stream.
            if let Some(window) = state.windows.iter_mut().find(|window| window.id == id) {
                window.reported_at_ms = self.now();
            }
            state.streams.is_empty()
        };
        if is_last {
            self.windows.stop();
        }
    }

    /// The waiting messages of each AI account: labels, counts, ages, and sender names, with no message text.
    fn inbox_summary(&self) -> impl Future<Output = Option<Lossless>> + use<> {
        let (env, platform) = (self.options.env.clone(), self.options.platform);
        let (home, now_ms) = (self.options.home.clone(), self.now() as f64);
        let read = spawn_blocking(move || connector_inbox_summary(&env, platform, &home, now_ms));
        async { read.await.ok() }
    }

    pub(super) async fn connector_inbox(&self) -> Answer {
        match self.inbox_summary().await {
            Some(summary) => Answer::lossless(200, &summary),
            None => Answer::error(500, "Cannot read ASB agent state."),
        }
    }
}

/// Watches the folder of the connector inbox while a board is connected. The timer also covers the messages that expire and a missing or new folder.
struct InboxWatch {
    server: Weak<Inner>,
    folder: String,
    watch: RefCell<Option<Watch>>,
    is_reading: Cell<bool>,
    /// A scan came while another one ran.
    is_pending: Cell<bool>,
    /// The JSON of the last summary.
    previous: RefCell<Option<String>>,
    timer: RefCell<Option<JoinSet<()>>>,
}

impl InboxWatch {
    fn start(server: &Rc<Inner>) -> Rc<Self> {
        let options = &server.options;
        let watch = Rc::new(Self {
            server: Rc::downgrade(server),
            folder: connector_inbox_dir(&options.env, options.platform, &options.home),
            watch: RefCell::default(),
            is_reading: Cell::default(),
            is_pending: Cell::default(),
            previous: RefCell::default(),
            timer: RefCell::default(),
        });
        let own = Rc::downgrade(&watch);
        let timer = every(INBOX_CHECK, move || {
            if let Some(own) = own.upgrade() {
                own.scan();
            }
        });
        watch.timer.replace(Some(timer));
        watch.scan();
        watch
    }

    fn scan(self: &Rc<Self>) {
        if self.is_reading.get() {
            self.is_pending.set(true);
            return;
        }
        let Some(server) = self.server.upgrade() else { return };
        self.keep_watch(&server);
        self.is_reading.set(true);
        let (summary, own) = (server.inbox_summary(), Rc::downgrade(self));
        spawn_local(async move {
            let summary = summary.await;
            // The watch stopped.
            let Some(own) = own.upgrade() else { return };
            if let (Some(summary), Some(server)) = (summary, own.server.upgrade()) {
                // Never log connector data.
                let summary = Some(js::stringify_lossless(&summary));
                if *own.previous.borrow() != summary {
                    server.snapshot.broadcast("dashboard", &json!({ "reason": "connector-inbox" }));
                }
                own.previous.replace(summary);
            }
            own.is_reading.set(false);
            if own.is_pending.take() {
                own.scan();
            }
        });
    }

    /// The folder, or the one above it until the first send makes the folder. With none of them the timer tries again.
    fn keep_watch(self: &Rc<Self>, server: &Inner) {
        if self.watch.borrow().is_some() {
            return;
        }
        let watch = server.watch.watch(&self.folder, false, self.on_event(|_, name| name.ends_with(".json"), false));
        let watch = watch.or_else(|_| {
            let is_folder = |folder: &str, name: &str| name == basename(folder);
            server.watch.watch(dirname(&self.folder), false, self.on_event(is_folder, true))
        });
        self.watch.replace(watch.ok());
    }

    /// Scans for an event with no name, or with a good one. `is_above`: the watch of the folder above, which then makes place for the one of the folder.
    fn on_event(self: &Rc<Self>, is_good: fn(&str, &str) -> bool, is_above: bool) -> crate::watchers::OnEvent {
        let own = Rc::downgrade(self);
        Rc::new(move |event| {
            let Some(own) = own.upgrade() else { return };
            let (is_scan, is_end) = match &event {
                WatchEvent::Failed => (false, true),
                WatchEvent::Change(name) | WatchEvent::Rename(name) => {
                    let is_scan = name.as_ref().is_none_or(|name| is_good(&own.folder, name));
                    (is_scan, is_scan && is_above)
                }
            };
            // At the next turn: a watch must not end inside its own event.
            if is_scan || is_end {
                spawn_local(async move {
                    if is_end {
                        own.watch.take();
                    }
                    if is_scan {
                        own.scan();
                    }
                });
            }
        })
    }
}
