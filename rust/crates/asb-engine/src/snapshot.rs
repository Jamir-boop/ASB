//! The board in memory (`DashboardSnapshot` of `src/dashboard-snapshot.mjs`): when the engine scans, what a reader gets between two scans, and the
//! events of the board and the phones. Everything runs on the thread of the engine, and no borrow of the state lives over an `await`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem;
use std::rc::{Rc, Weak};
use std::time::Duration;

use asb_core::js;
use asb_core::local_http::positive_integer;
use asb_core::platform::{Env, Platform};
use asb_core::reader::{FileChange, LoadError, WatchState};
use asb_core::row::{Row, key};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::task::spawn_local;

use crate::board::Board;
use crate::http::{Reply, Response, StreamSender, stream};
use crate::load::SourceHint;
use crate::ordered::OrderedMap;
use crate::saved_list::{ReadRevision, SavedList, StaleList, content_text};
use crate::tasks::catch_panic;
use crate::usage::{Clock, LocalFuture, Shared};
use crate::watchers::{FileWatch, FolderChange, ReadWatchPaths, Timeout, Watchers};

const DEFAULT_DEBOUNCE_MS: f64 = 500.0;
/// Service mode without full watch coverage: the age of the last full scan that starts the next one. Also the time between two checks of the active
/// sources.
pub const SERVICE_SAFETY_SCAN_MS: f64 = 30_000.0;
/// The safety scan with full watch coverage, also while a local row works.
const SERVICE_REST_SCAN_MS: f64 = 300_000.0;
const DESKTOP_SCAN_MS: f64 = 5_000.0;
const BUSY_MS: f64 = 2_000.0;
const IDLE_MS: f64 = 5_000.0;
const RETRY_MS: f64 = 5_000.0;
const RAISE_GAP_MS: f64 = 2_000.0;
/// A large burst needs one provider index check, with no unbounded filename queue.
const MAX_HINTS: usize = 128;
/// The apps whose readers keep the reads of single files.
const HINTED_SOURCES: [&str; 2] = ["codex", "claude"];

/// The board of one scan. A user action changes its row in place, and each such change ends in `Snapshot::invalidate`. Never hold a borrow over an
/// `await`.
pub type SharedBoard = Rc<RefCell<Board>>;

/// What the readers can trust in one scan; `None` for a full scan of the app.
#[derive(Clone, Debug, Default)]
pub struct SourceScans {
    pub codex: Option<WatchState>,
    /// Claude, and every other app that asks.
    pub claude: Option<WatchState>,
}

pub type SourceChanged = Box<dyn Fn(&'static str, &FileChange)>;
pub type LoadBoard = Rc<dyn Fn(SourceScans) -> LocalFuture<Result<Board, LoadError>>>;
/// `checkSourceStatus` of the cached board.
pub type CheckSources = Rc<dyn Fn(&Board) -> LocalFuture<Result<Vec<SourceHint>, LoadError>>>;
/// More fields of a `dashboard` event (the panel tag) for the cached board of its time; `None` when they cannot be read.
pub type EventFields = Rc<dyn Fn(Option<SharedBoard>) -> LocalFuture<Option<Map<String, Value>>>>;

pub struct SnapshotOptions {
    pub load: LoadBoard,
    /// A watched file of Codex or Claude changed (`Readers::invalidate`). The calls come before the load of the next scan.
    pub source_changed: SourceChanged,
    pub check_sources: CheckSources,
    /// `None`: nothing is watched.
    pub watch_paths: Option<ReadWatchPaths>,
    pub watch: Rc<dyn FileWatch>,
    pub platform: Platform,
    pub debounce_ms: f64,
    pub now: Clock,
    /// The engine scans also when nobody reads.
    pub is_service: bool,
    pub event_fields: Option<EventFields>,
    /// `last-list.json`; empty for none. Only a service has one.
    pub saved_list_file: String,
    /// Empty while the engine has none.
    pub machine_id: Rc<dyn Fn() -> String>,
    pub sources_revision: ReadRevision,
}

impl SnapshotOptions {
    pub fn new(env: &Env, watch: Rc<dyn FileWatch>, now: Clock, load: LoadBoard) -> Self {
        Self {
            load,
            source_changed: Box::new(|_, _| {}),
            check_sources: Rc::new(check_sources),
            watch_paths: None,
            watch,
            platform: Platform::CURRENT,
            debounce_ms: positive_integer(
                env.get("DASHBOARD_WATCH_DEBOUNCE_MS").map(String::as_str),
                DEFAULT_DEBOUNCE_MS,
            ),
            now,
            is_service: false,
            event_fields: None,
            saved_list_file: String::new(),
            machine_id: Rc::new(String::new),
            sources_revision: Rc::new(|| Box::pin(async { Ok(None) })),
        }
    }
}

fn check_sources(board: &Board) -> LocalFuture<Result<Vec<SourceHint>, LoadError>> {
    let check = board.hidden.source_check.clone();
    Box::pin(async move {
        let Some(check) = check else { return Ok(Vec::new()) };
        crate::tasks::scan_work(move || check.run()).await.map_err(|error| LoadError::new(error.to_string()))
    })
}

/// What a change does to the board in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalidation {
    /// Drops the cached board: the next reader waits for a full scan.
    pub hard: bool,
    /// The next scan has something new.
    pub dirty: bool,
}

impl Invalidation {
    pub const HARD: Self = Self { hard: true, dirty: true };
    /// Readers keep the cached board until the next scan.
    pub const SOFT: Self = Self { hard: false, dirty: true };
    /// A row changed in place, so no scan is necessary.
    pub const IN_PLACE: Self = Self { hard: false, dirty: false };
}

/// The window of an open for the GNOME Shell extension, in the form of the `asb-raise` event.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Raise {
    /// The desktop file of an app.
    App(String),
    /// The window of this process, and its title when the read found one.
    Window {
        pid: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
}

struct Cached {
    board: SharedBoard,
    at_ms: f64,
}

/// The list content of the cached board at one revision; an in-place change moves the revision, so the text is made again.
struct ListState {
    board: SharedBoard,
    revision: u64,
    text: Rc<str>,
}

struct FullScan {
    at_ms: f64,
    /// `None`: the watches were not complete during the scan.
    epoch: Option<u64>,
}

/// The changed files of each app since the last scan, each with `FileChange::index`.
type Hints = OrderedMap<&'static str, OrderedMap<String, bool>>;
type Scan = Shared<Result<SharedBoard, LoadError>>;

struct Client {
    id: u64,
    sender: StreamSender,
}

struct State {
    scan: Option<Scan>,
    forced_scan: Option<Scan>,
    cache: Option<Cached>,
    is_dirty: bool,
    generation: u64,
    /// Moves with each scan that changed the list and with each invalidation. Each in-place change of a cached row ends in an invalidation, so the
    /// revision shows it.
    revision: u64,
    list: Option<ListState>,
    is_list_reusable: bool,
    last_scan_started_at_ms: f64,
    retry_after_ms: f64,
    is_closed: bool,
    invalidation_timer: Option<Timeout>,
    invalidation_reason: String,
    service_timer: Option<Timeout>,
    service_due_at_ms: f64,
    status_timer: Option<Timeout>,
    hints: Hints,
    full_scans: HashMap<&'static str, FullScan>,
    clients: Vec<Client>,
    last_client_id: u64,
    /// The reasons of the `dashboard` events that wait for their fields. `Some` while a task sends them.
    waiting_events: Option<Vec<String>>,
    raised: HashMap<Raise, f64>,
}

struct Inner {
    options: SnapshotOptions,
    watchers: Rc<Watchers>,
    saved_list: Rc<SavedList>,
    state: RefCell<State>,
}

#[derive(Clone)]
pub struct Snapshot(Rc<Inner>);

/// Equal JSON fields in the same order. `false` can also be a list with an equal text.
fn is_same_list(a: &Board, b: &Board) -> bool {
    a.providers == b.providers
        && a.messages == b.messages
        && a.refresh_interval_ms == b.refresh_interval_ms
        && a.pinned_order == b.pinned_order
        && a.persistent_unread == b.persistent_unread
        && a.sources_revision == b.sources_revision
        && a.threads.len() == b.threads.len()
        && a.threads.iter().zip(&b.threads).all(|(a, b)| is_same_object(&a.fields, &b.fields))
}

fn is_same_object(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.0 == b.0 && is_same_value(a.1, b.1))
}

fn is_same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => is_same_object(a, b),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| is_same_value(a, b)),
        _ => a == b,
    }
}

/// The scan interval comes from the local rows; the JSON interval also counts member rows, for the board and the phone.
fn scan_interval_ms(board: Option<&Board>) -> f64 {
    let interval = board.map(|board| board.hidden.local_refresh_interval_ms.unwrap_or(board.refresh_interval_ms));
    if interval == Some(2_000) { BUSY_MS } else { IDLE_MS }
}

/// `nextStatusCheckAtMs`; 0 is no time.
fn next_status_check_at_ms(board: &Board) -> f64 {
    let at_ms = board.hidden.next_status_check_at_ms;
    if at_ms == 0.0 { f64::INFINITY } else { at_ms }
}

fn stopped() -> LoadError {
    LoadError::new("The scan stopped.")
}

/// The cached board, or the result of the scan.
async fn result_of(
    board: Result<SharedBoard, impl Future<Output = Option<Result<SharedBoard, LoadError>>>>,
) -> Result<SharedBoard, LoadError> {
    match board {
        Ok(board) => Ok(board),
        Err(scan) => scan.await.unwrap_or_else(|| Err(stopped())),
    }
}

impl Snapshot {
    pub fn new(options: SnapshotOptions) -> Self {
        let SnapshotOptions { platform, is_service, .. } = options;
        let file = if is_service { options.saved_list_file.clone() } else { String::new() };
        let (machine_id, sources_revision) = (options.machine_id.clone(), options.sources_revision.clone());
        let saved_list = SavedList::new(file, machine_id, sources_revision, options.now.clone());
        let state = State {
            scan: None,
            forced_scan: None,
            cache: None,
            is_dirty: false,
            generation: 0,
            revision: 0,
            list: None,
            is_list_reusable: true,
            last_scan_started_at_ms: f64::NEG_INFINITY,
            retry_after_ms: 0.0,
            is_closed: false,
            invalidation_timer: None,
            invalidation_reason: "file-change".to_owned(),
            service_timer: None,
            service_due_at_ms: f64::INFINITY,
            status_timer: None,
            hints: Hints::default(),
            full_scans: HashMap::new(),
            clients: Vec::new(),
            last_client_id: 0,
            waiting_events: None,
            raised: HashMap::new(),
        };
        Self(Rc::new_cyclic(|inner: &Weak<Inner>| {
            let (watch, now, paths) = (options.watch.clone(), options.now.clone(), options.watch_paths.clone());
            let inner = inner.clone();
            let on_change = Box::new(move |change| {
                if let Some(inner) = inner.upgrade() {
                    inner.folder_changed(change);
                }
            });
            let watchers = Watchers::new(watch, platform, now, paths, on_change);
            Inner { options, watchers, saved_list, state: RefCell::new(state) }
        }))
    }

    /// The server listens: reads the saved list, and starts the scans of a service and the watches.
    pub fn start(&self) {
        let inner = &self.0;
        inner.saved_list.start();
        if inner.options.is_service {
            inner.poll();
        }
        if inner.options.watch_paths.is_some() {
            inner.watchers.retry();
        }
    }

    /// Stops the timers and the watches, and ends the event streams. A scan that runs ends without a new timer.
    pub fn close(&self) {
        let inner = &self.0;
        inner.saved_list.close();
        inner.watchers.close();
        let clients = {
            let mut state = inner.state.borrow_mut();
            state.is_closed = true;
            (state.invalidation_timer, state.service_timer, state.status_timer) = (None, None, None);
            mem::take(&mut state.clients)
        };
        clients.into_iter().for_each(|client| client.sender.end());
    }

    /// The board: the cached one while it is good, else the one of the scan that runs or of a new one. `force`: a scan that starts after this call. The
    /// scan starts now, not at the first poll, and a caller that goes away does not stop it.
    pub fn load(&self, force: bool) -> impl Future<Output = Result<SharedBoard, LoadError>> + use<> {
        result_of(self.0.load(force).map_err(Shared::wait))
    }

    /// The cached board, with no scan.
    pub fn cached(&self) -> Option<SharedBoard> {
        self.0.cached()
    }

    /// The JSON text of the list without its time.
    pub fn list_text(&self, board: &SharedBoard) -> Rc<str> {
        self.0.list_text(board)
    }

    /// The saved list until the first good scan of the engine. It starts this scan.
    pub async fn stale_list(&self) -> Option<StaleList> {
        let list = self.0.saved_list.stale().await?;
        if self.0.state.borrow().scan.is_none() {
            // The reader does not wait for the scan, and an error plans the next one.
            let _ = self.0.load(false);
        }
        Some(list)
    }

    /// A change that no scan and no watch saw. The `dashboard` event has the reason.
    pub fn invalidate(&self, reason: &str, change: Invalidation) {
        self.0.invalidate(reason, change);
    }

    /// An event for every board, phone, and top bar.
    pub fn broadcast(&self, event: &str, data: &Value) {
        self.0.broadcast(event, data);
    }

    /// The `asb-raise` event of one successful open: at most one in 2 s for the same target, so a second open of the same row never drops a different
    /// target. A target stays in memory only for its 2 s; nothing is logged or written.
    pub fn raise(&self, raise: Raise) -> bool {
        let now_ms = self.0.now_ms();
        let event = json!(raise);
        // A window with no title and one with an empty title are the same target.
        let target = match raise {
            Raise::Window { pid, title } => Raise::Window { pid, title: Some(title.unwrap_or_default()) },
            app @ Raise::App(_) => app,
        };
        {
            let raised = &mut self.0.state.borrow_mut().raised;
            // When the clock goes back, an old time does not hold the target back.
            if raised.get(&target).is_some_and(|last_ms| (0.0..RAISE_GAP_MS).contains(&(now_ms - last_ms))) {
                return false;
            }
            raised.insert(target, now_ms);
            raised.retain(|_, at_ms| *at_ms >= now_ms - RAISE_GAP_MS);
        }
        self.0.broadcast("asb-raise", &event);
        true
    }

    /// Answers `GET /api/events` with a stream that stays open. `head` has the headers that the server set before, `connected` more fields of the
    /// first event. `on_close` runs at the end of the stream: `request.on('close')`.
    pub fn serve_events(
        &self,
        response: Response,
        head: Reply,
        connected: Map<String, Value>,
        on_close: impl FnOnce() + 'static,
    ) {
        let (sender, body) = stream();
        let reply = head
            .header("content-type", "text/event-stream; charset=utf-8")
            .header("cache-control", "no-cache, no-transform")
            .header("connection", "keep-alive");
        drop(response.send(reply.stream(body)));
        sender.write("\n");
        let mut data = json!({ "reason": "connected", "listEvents": self.0.options.is_service });
        data.as_object_mut().into_iter().for_each(|data| data.extend(connected.clone()));
        sender.write(event_text("connected", &data));
        let id = {
            let mut state = self.0.state.borrow_mut();
            state.last_client_id += 1;
            let id = state.last_client_id;
            state.clients.push(Client { id, sender: sender.clone() });
            id
        };
        let inner = Rc::downgrade(&self.0);
        spawn_local(async move {
            sender.closed().await;
            on_close();
            if let Some(inner) = inner.upgrade() {
                inner.state.borrow_mut().clients.retain(|client| client.id != id);
            }
        });
    }

    /// For the tests.
    pub fn activity(&self) -> Activity {
        let state = self.0.state.borrow();
        let of = |timer: &Option<Timeout>| timer.as_ref().map(Timeout::remaining);
        let retry = self.0.watchers.retry_timer();
        let timers = [of(&state.invalidation_timer), retry, of(&state.service_timer), of(&state.status_timer)];
        Activity { timers, clients: state.clients.len() }
    }
}

/// What a snapshot waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Activity {
    /// The time until each timer runs: the follow-up scan, the retry of the watches, the scan of the service, and the check of the active sources.
    pub timers: [Option<Duration>; 4],
    /// The open event streams.
    pub clients: usize,
}

fn event_text(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {}\n\n", js::stringify(data))
}

impl Inner {
    fn now_ms(&self) -> f64 {
        (self.options.now)() as f64
    }

    fn cached(&self) -> Option<SharedBoard> {
        self.state.borrow().cache.as_ref().map(|cache| cache.board.clone())
    }

    /// The last scan decides between rest and work, so a change takes effect at the next scan.
    fn full_scan_interval_ms(&self) -> f64 {
        match (self.options.is_service, self.watchers.has_coverage()) {
            (false, _) => DESKTOP_SCAN_MS,
            (true, true) => SERVICE_REST_SCAN_MS,
            (true, false) => SERVICE_SAFETY_SCAN_MS,
        }
    }

    fn is_full_scan_due(&self, state: &State) -> bool {
        HINTED_SOURCES.iter().any(|source| {
            let age_ms = state.full_scans.get(source).map_or(f64::INFINITY, |scan| self.now_ms() - scan.at_ms);
            !(0.0..self.full_scan_interval_ms()).contains(&age_ms)
        })
    }

    /// The cached board can answer a reader now.
    fn is_cache_good(&self, state: &State, cache: &Cached) -> bool {
        let now_ms = self.now_ms();
        let age_ms = now_ms - cache.at_ms;
        let (interval_ms, status_at_ms) = {
            let board = cache.board.borrow();
            (scan_interval_ms(Some(&board)), next_status_check_at_ms(&board))
        };
        let ttl_ms = if self.watchers.has_coverage() { self.full_scan_interval_ms() } else { interval_ms };
        let is_held_back = state.is_dirty && interval_ms == BUSY_MS && now_ms - state.last_scan_started_at_ms < BUSY_MS;
        let is_valid = !self.is_full_scan_due(state)
            && now_ms < status_at_ms
            && ((!state.is_dirty && age_ms < ttl_ms) || is_held_back);
        age_ms >= 0.0 && (is_valid || now_ms < state.retry_after_ms)
    }

    /// The cached board, or the scan to wait for.
    fn load(self: &Rc<Self>, force: bool) -> Result<SharedBoard, Scan> {
        let mut state = self.state.borrow_mut();
        if !force
            && let Some(cache) = &state.cache
            && self.is_cache_good(&state, cache)
        {
            return Ok(cache.board.clone());
        }
        let Some(last_scan) = state.scan.clone() else {
            state.last_scan_started_at_ms = self.now_ms();
            let (generation, hints) = (state.generation, mem::take(&mut state.hints));
            let scan = Shared::spawn(self.clone().scan(force, generation, hints));
            state.scan = Some(scan.clone());
            return Err(scan);
        };
        if !force {
            return Err(last_scan);
        }
        // The scan in flight can predate the caller's change: forced callers share one scan that starts after it.
        let forced_scan = state.forced_scan.get_or_insert_with(|| {
            let (last_scan, inner) = (last_scan.wait(), self.clone());
            Shared::spawn(async move {
                // Also after a scan that failed.
                let _ = last_scan.await;
                inner.state.borrow_mut().forced_scan = None;
                result_of(inner.load(true).map_err(Shared::wait)).await
            })
        });
        Err(forced_scan.clone())
    }

    async fn scan(self: Rc<Self>, force: bool, generation: u64, hints: Hints) -> Result<SharedBoard, LoadError> {
        let work = async {
            let (board, reason) = self.read_board(force, hints).await?;
            Ok(self.keep_board(board, generation, &reason))
        };
        // A panic is a failed scan: the next one can be good.
        let result = catch_panic(work).await.unwrap_or_else(|| Err(stopped()));
        if result.is_err() {
            self.watchers.start_epoch();
            let mut state = self.state.borrow_mut();
            state.is_dirty = true;
            state.retry_after_ms = self.now_ms() + RETRY_MS;
        }
        let has_change = {
            let mut state = self.state.borrow_mut();
            state.scan = None;
            state.is_dirty && !state.is_closed
        };
        if has_change {
            self.schedule_invalidation("file-change");
        }
        result
    }

    /// The new board and the reason of its scan.
    async fn read_board(self: &Rc<Self>, force: bool, hints: Hints) -> Result<(Board, String), LoadError> {
        if self.state.borrow().is_dirty {
            self.reconcile_watches().await?;
            // A reconcile in flight can predate the structure event that made this scan dirty.
            if self.watchers.has_structure_events() {
                self.reconcile_watches().await?;
            }
        }
        let hints: Vec<(&'static str, Vec<FileChange>)> = hints
            .ordered()
            .into_iter()
            .map(|(source, files)| {
                let changes = files.ordered().into_iter();
                (*source, changes.map(|(path, index)| FileChange { file_path: path.clone(), index: *index }).collect())
            })
            .collect();
        for (source, changes) in &hints {
            changes.iter().for_each(|change| (self.options.source_changed)(source, change));
        }
        let reason = {
            let state = self.state.borrow();
            if state.is_dirty { state.invalidation_reason.clone() } else { "status-check".to_owned() }
        };
        let (epoch, at_ms) = (self.watchers.epoch(), self.now_ms());
        let [codex, claude] = HINTED_SOURCES.map(|source| {
            let changes = hints.iter().find(|(hinted, _)| *hinted == source).map(|(_, changes)| changes.clone());
            let changes = changes.unwrap_or_default();
            // shortcut: a lost event on an inactive or new file waits for the 5 min safety scan; active source files are checked every 30 s, go back to
            // full scans if watch events prove unreliable
            let is_trusted = !force
                && self.is_last_scan_good(source, epoch, at_ms)
                && changes.iter().all(|change| !change.file_path.is_empty());
            is_trusted.then(|| self.watchers.watch_state(source, changes))
        });
        let full = [codex.is_none(), claude.is_none()];
        let board = (self.options.load)(SourceScans { codex, claude }).await?;
        let is_covered = self.watchers.has_coverage() && epoch == self.watchers.epoch();
        let mut state = self.state.borrow_mut();
        for (source, _) in HINTED_SOURCES.into_iter().zip(full).filter(|(_, is_full)| *is_full) {
            state.full_scans.insert(source, FullScan { at_ms, epoch: is_covered.then_some(epoch) });
        }
        Ok((board, reason))
    }

    /// The watches saw each change since the last full scan of the app, and that scan is not too old.
    fn is_last_scan_good(&self, source: &str, epoch: u64, now_ms: f64) -> bool {
        self.watchers.has_coverage()
            && self.state.borrow().full_scans.get(source).is_some_and(|scan| {
                scan.epoch == Some(epoch) && (0.0..self.full_scan_interval_ms()).contains(&(now_ms - scan.at_ms))
            })
    }

    async fn reconcile_watches(&self) -> Result<(), LoadError> {
        match self.watchers.reconcile(true) {
            Some(reconcile) => reconcile.wait().await.unwrap_or_else(|| Err(stopped())),
            None => Ok(()),
        }
    }

    /// The end of a good scan. Only a scan that changed the list moves the revision and tells the clients, also a timer scan.
    fn keep_board(self: &Rc<Self>, board: Board, generation: u64, reason: &str) -> SharedBoard {
        let cached = self.cached();
        let cached_text = cached.as_ref().map(|cached| self.list_text(cached));
        // The comparison of the fields saves the text of a list that is the same.
        let is_same =
            self.state.borrow().is_list_reusable && cached.is_some_and(|cached| is_same_list(&cached.borrow(), &board));
        let text = cached_text.clone().filter(|_| is_same).unwrap_or_else(|| content_text(&board).into());
        let is_changed = cached_text.as_ref() != Some(&text);
        let board = Rc::new(RefCell::new(board));
        {
            let mut state = self.state.borrow_mut();
            state.cache = Some(Cached { board: board.clone(), at_ms: self.now_ms() });
            state.revision += u64::from(is_changed);
            state.list = Some(ListState { board: board.clone(), revision: state.revision, text });
            state.is_list_reusable = true;
            state.retry_after_ms = 0.0;
        }
        self.arm_status_timer(Some(&board));
        {
            let mut state = self.state.borrow_mut();
            if generation == state.generation {
                state.is_dirty = false;
            }
        }
        if is_changed {
            self.announce(reason);
        }
        self.saved_list.save(&board);
        // A scan that starts the work brings a 5 min timer of the rest forward; the poll's own scan sets its timer itself.
        let has_later_timer = {
            let state = self.state.borrow();
            state.service_timer.is_some()
                && !state.is_closed
                && self.now_ms() + self.service_delay_ms(&state, &board.borrow()) < state.service_due_at_ms
        };
        if has_later_timer {
            self.arm_service_timer(&board);
        }
        board
    }

    fn list_text(&self, board: &SharedBoard) -> Rc<str> {
        let mut state = self.state.borrow_mut();
        let kept = state.list.as_ref().filter(|list| Rc::ptr_eq(&list.board, board) && list.revision == state.revision);
        if let Some(kept) = kept {
            return kept.text.clone();
        }
        let text: Rc<str> = content_text(&board.borrow()).into();
        if state.cache.as_ref().is_some_and(|cache| Rc::ptr_eq(&cache.board, board)) {
            state.list = Some(ListState { board: board.clone(), revision: state.revision, text: text.clone() });
        }
        text
    }

    fn broadcast(&self, event: &str, data: &Value) {
        let text = event_text(event, data);
        for client in &self.state.borrow().clients {
            client.sender.write(text.clone());
        }
    }

    /// The `dashboard` event. With event fields, the events wait for them and keep their order.
    fn announce(self: &Rc<Self>, reason: &str) {
        let Some(fields) = self.options.event_fields.clone() else {
            return self.broadcast("dashboard", &json!({ "reason": reason }));
        };
        // The board of the call: a scan that sends the event can end before the task below starts.
        let mut first = Some(self.cached());
        let mut state = self.state.borrow_mut();
        if let Some(waiting) = &mut state.waiting_events {
            return waiting.push(reason.to_owned());
        }
        state.waiting_events = Some(vec![reason.to_owned()]);
        let inner = self.clone();
        spawn_local(async move {
            loop {
                let reasons = inner.state.borrow_mut().waiting_events.take().filter(|reasons| !reasons.is_empty());
                let Some(reasons) = reasons else { return };
                inner.state.borrow_mut().waiting_events = Some(Vec::new());
                for reason in reasons {
                    let mut data = Map::from_iter([("reason".to_owned(), reason.into())]);
                    // The next events wait for this task, so it goes on after a panic.
                    let board = first.take().unwrap_or_else(|| inner.cached());
                    data.extend(catch_panic(fields(board)).await.flatten().unwrap_or_default());
                    inner.broadcast("dashboard", &data.into());
                }
            }
        });
    }

    fn invalidate(self: &Rc<Self>, reason: &str, change: Invalidation) {
        let Invalidation { hard, dirty } = change;
        if hard {
            self.watchers.start_epoch();
        }
        {
            let state = &mut *self.state.borrow_mut();
            state.is_list_reusable = false;
            // First, so a client that gets the event below reads the new revision.
            let last_revision = state.revision;
            state.revision += 1;
            // A soft dirty change leaves the cached rows as they are (the next scan shows it), so their list text stays.
            if let Some(list) = state.list.as_mut().filter(|list| !hard && dirty && list.revision == last_revision) {
                list.revision = state.revision;
            }
            state.is_dirty |= dirty;
            // A scan in flight predates this change and must not clear the dirty mark.
            state.generation += u64::from(hard || dirty);
            if hard {
                state.full_scans.clear();
                (state.cache, state.list) = (None, None);
            }
        }
        let is_service = self.options.is_service;
        // A service sends a soft dirty change after its follow-up scan, only when the list changed.
        if !is_service || hard || !dirty {
            self.announce(reason);
        }
        // No file event follows a peer change: the service gets the follow-up scan of a source event, also with no reader.
        if is_service && dirty && !hard && !self.state.borrow().is_closed {
            self.schedule_invalidation(reason);
        }
    }

    fn schedule_invalidation(self: &Rc<Self>, reason: &str) {
        let mut state = self.state.borrow_mut();
        state.is_dirty = true;
        reason.clone_into(&mut state.invalidation_reason);
        if state.invalidation_timer.is_some() {
            return;
        }
        let now_ms = self.now_ms();
        let is_busy = scan_interval_ms(state.cache.as_ref().map(|cache| cache.board.borrow()).as_deref()) == BUSY_MS;
        let rest_ms = if is_busy { BUSY_MS - (now_ms - state.last_scan_started_at_ms) } else { 0.0 };
        let delay_ms = self.options.debounce_ms.max(state.retry_after_ms - now_ms).max(rest_ms).max(0.0);
        state.invalidation_timer = Some(self.timer(delay_ms, Self::follow_up));
    }

    /// `run` after the delay, unless the engine is gone.
    fn timer(self: &Rc<Self>, delay_ms: f64, run: fn(&Rc<Self>)) -> Timeout {
        let inner = Rc::downgrade(self);
        Timeout::new(delay_ms, move || {
            if let Some(inner) = inner.upgrade() {
                run(&inner);
            }
        })
    }

    /// The end of the time after a change.
    fn follow_up(self: &Rc<Self>) {
        let (has_scan_to_make, has_event) = {
            let mut state = self.state.borrow_mut();
            state.invalidation_timer = None;
            if state.is_closed || state.scan.is_some() {
                return;
            }
            // One shared follow-up scan covers the burst before clients read the snapshot.
            // The scan sends the event itself, only when the list changed. A read that already scanned leaves no dirty mark.
            let has_reader = !state.clients.is_empty() || self.options.is_service;
            (state.cache.is_some() && state.is_dirty && has_reader, state.cache.is_none() || state.is_dirty)
        };
        if has_scan_to_make {
            let (board, inner) = (self.load(false).map_err(Shared::wait), self.clone());
            spawn_local(async move {
                if result_of(board).await.is_err() && !inner.state.borrow().is_closed {
                    inner.invalidate("source-unavailable", Invalidation::SOFT);
                }
            });
        } else if has_event {
            let reason = self.state.borrow().invalidation_reason.clone();
            self.invalidate(&reason, Invalidation::IN_PLACE);
        }
    }

    fn folder_changed(self: &Rc<Self>, change: FolderChange) {
        if let FolderChange::File(source, change) = change {
            let mut state = self.state.borrow_mut();
            state.generation += 1;
            if let Some(source) = source.filter(|source| HINTED_SOURCES.contains(source)) {
                let files = state.hints.get_or_insert_with(source, OrderedMap::default);
                if !files.contains("") {
                    if change.file_path.is_empty() || files.len() >= MAX_HINTS {
                        *files = OrderedMap::default();
                        files.get_or_insert_with(String::new(), || true);
                    } else {
                        *files.get_or_insert_with(change.file_path, || false) |= change.index;
                    }
                }
            }
        }
        self.schedule_invalidation("file-change");
    }

    /// Checks the active sources each 30 s, while a local row works or waits.
    fn arm_status_timer(self: &Rc<Self>, board: Option<&SharedBoard>) {
        let is_active = |row: &Row| {
            let is_on = |key| row.fields.get(key).is_some_and(js::truthy);
            !is_on(key::REMOTE) && !is_on(key::ARCHIVED) && matches!(row.text(key::STATE), "working" | "waiting")
        };
        let has_active_row =
            self.options.is_service && board.is_some_and(|board| board.borrow().threads.iter().any(is_active));
        let mut state = self.state.borrow_mut();
        if !has_active_row {
            state.status_timer = None;
        } else if state.status_timer.is_none() && !state.is_closed {
            state.status_timer = Some(self.timer(SERVICE_SAFETY_SCAN_MS, |inner| {
                inner.state.borrow_mut().status_timer = None;
                spawn_local(inner.clone().check_status());
            }));
        }
    }

    async fn check_status(self: Rc<Self>) {
        if self.state.borrow().is_closed {
            return;
        }
        if self.read_changed_sources().await.is_err() {
            self.invalidate("source-unavailable", Invalidation::SOFT);
        }
        self.arm_status_timer(self.cached().as_ref());
    }

    /// One scan when an active source changed with no event.
    async fn read_changed_sources(self: &Rc<Self>) -> Result<(), LoadError> {
        let Some(board) = self.cached() else { return Ok(()) };
        let check = (self.options.check_sources)(&board.borrow());
        let found = check.await?;
        if found.is_empty() {
            return Ok(());
        }
        {
            let mut state = self.state.borrow_mut();
            for SourceHint { source, change } in found {
                let files = state.hints.get_or_insert_with(source, OrderedMap::default);
                *files.get_or_insert_with(change.file_path, || false) = change.index;
            }
            state.is_dirty = true;
            state.generation += 1;
        }
        let board = self.load(false).map_err(Shared::wait);
        result_of(board).await.map(drop)
    }

    fn service_delay_ms(&self, state: &State, board: &Board) -> f64 {
        if !self.watchers.has_coverage() {
            return scan_interval_ms(Some(board));
        }
        let now_ms = self.now_ms();
        let interval_ms = self.full_scan_interval_ms();
        let full_scan_ms = state.full_scans.values().map(|scan| scan.at_ms + interval_ms - now_ms);
        let status_ms = (next_status_check_at_ms(board) - now_ms).max(2_000.0);
        full_scan_ms.fold(status_ms, f64::min).max(state.retry_after_ms - now_ms).max(0.0)
    }

    fn arm_service_timer(self: &Rc<Self>, board: &SharedBoard) {
        let delay_ms = self.service_delay_ms(&self.state.borrow(), &board.borrow());
        self.arm_service_timer_in(delay_ms);
    }

    fn arm_service_timer_in(self: &Rc<Self>, delay_ms: f64) {
        let mut state = self.state.borrow_mut();
        state.service_due_at_ms = self.now_ms() + delay_ms;
        state.service_timer = Some(self.timer(delay_ms, Self::poll));
    }

    /// The scans of a service with no reader.
    fn poll(self: &Rc<Self>) {
        {
            let mut state = self.state.borrow_mut();
            if state.is_closed {
                return;
            }
            state.service_timer = None;
        }
        let board = self.load(false).map_err(Shared::wait);
        let inner = self.clone();
        spawn_local(async move {
            let board = result_of(board).await;
            if inner.state.borrow().is_closed {
                return;
            }
            match board {
                Ok(board) => inner.arm_service_timer(&board),
                Err(_) => inner.arm_service_timer_in(RETRY_MS),
            }
        });
    }
}

/// The opens that run. A second open of the same row and target while the first runs shares its result: its activation token is dropped (one token for
/// one spawn).
pub struct Opens<T: Clone>(Rc<RefCell<HashMap<String, Shared<Option<T>>>>>);

impl<T: Clone> Default for Opens<T> {
    fn default() -> Self {
        Self(Rc::default())
    }
}

impl<T: Clone + 'static> Opens<T> {
    /// `via` is the target that the caller asked for. The open goes on when the caller goes away. `None`: it panicked, or the program ends.
    pub async fn open_once(&self, row: &Row, via: Option<&str>, open: impl Future<Output = T> + 'static) -> Option<T> {
        if via == Some("resume") {
            return Shared::spawn(catch_panic(open)).wait().await.flatten();
        }
        let is_on = |key| row.fields.get(key).is_some_and(js::truthy);
        let own_target = if is_on(key::OPENS_IN_RUNE) {
            "rune"
        } else if is_on(key::OPENS_IN_KITTY) {
            "cli"
        } else {
            "default"
        };
        let first_text =
            |texts: [&'static str; 2]| texts.map(|key| row.text(key)).into_iter().find(|text| !text.is_empty());
        let provider = Some(row.text(key::PROVIDER)).filter(|provider| !provider.is_empty()).unwrap_or("codex");
        let id = first_text([key::ID, key::EXTERNAL_ID]).unwrap_or_default();
        let open_key = format!("{}:{provider}:{id}", via.unwrap_or(own_target));
        let running = self.0.borrow().get(&open_key).cloned();
        let running = running.unwrap_or_else(|| {
            let (opens, ended_key) = (self.0.clone(), open_key.clone());
            let running = Shared::spawn(async move {
                let result = catch_panic(open).await;
                opens.borrow_mut().remove(&ended_key);
                result
            });
            self.0.borrow_mut().insert(open_key, running.clone());
            running
        });
        running.wait().await.flatten()
    }
}
