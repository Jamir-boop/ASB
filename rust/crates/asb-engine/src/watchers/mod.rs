//! The watched folders of the board: which folders have a watch now, what a change of a folder does to them, and what a scan can trust.
//! `SystemWatch` is the watch of this system.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::mem;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use asb_core::data_cache::{path_signature, stat_signature};
use asb_core::folder::read_dir_entries;
use asb_core::path;
use asb_core::platform::Platform;
use asb_core::reader::{FileChange, LoadError, WatchState};
use asb_core::runtime_text::{SystemCall as _, uninterrupted};
use tokio::task::JoinError;
use tokio::time::Instant;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, test))]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::SystemWatch;
#[cfg(windows)]
pub use windows::SystemWatch;

use crate::ordered::OrderedMap;
use crate::tasks::catch_panic;
use crate::usage::{Clock, LocalFuture, Shared, Timer};
use crate::watch_paths::WatchSpec;

/// Real failures retry after this time, missing optional roots after the longer one.
const RETRY_MS: f64 = 5_000.0;
const OPTIONAL_RETRY_MS: f64 = 60_000.0;
/// The directory set almost never changes: events keep it current, and a full walk before a dirty scan is the safety net.
const WALK_MS: f64 = 300_000.0;
/// A large burst needs one full walk, with no unbounded structure queue.
const MAX_STRUCTURE_EVENTS: usize = 64;

/// An event of `fs.watch`. The name is the path below the watched folder, or the last part of the watched path itself; `None` when the system gave none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEvent {
    Change(Option<String>),
    Rename(Option<String>),
    /// The event `error`: the watch gives no more events.
    Failed,
}

pub type OnEvent = Rc<dyn Fn(WatchEvent)>;

/// A running watch. It ends when the value goes away.
pub type Watch = Box<dyn Any>;

/// `stat` of a watched path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WatchedInfo {
    /// The device and the inode.
    pub signature: (f64, f64),
    pub is_folder: bool,
}

/// The file events of one system, and the two looks at the disk that the watched folders need. Tests give their own.
pub trait FileWatch {
    /// `fs.watch(path, { recursive }, onEvent)`. The first event comes after the return. An error of the kind `Unsupported` for a recursive watch
    /// makes one watch for each folder.
    fn watch(&self, path: &str, recursive: bool, on_event: OnEvent) -> io::Result<Watch>;

    fn stat(&self, path: &str) -> LocalFuture<io::Result<WatchedInfo>> {
        let path = path.to_owned();
        let stat = move || {
            let info = uninterrupted(|| fs::metadata(&path)).with_path("stat", &path)?;
            // The `Metadata` of Windows has no file ID.
            let signature = if cfg!(windows) { path_signature(&path)? } else { stat_signature(&info) };
            Ok(WatchedInfo { signature: (signature.dev, signature.ino), is_folder: info.is_dir() })
        };
        Box::pin(async { crate::tasks::scan_work(stat).await.unwrap_or_else(stopped) })
    }

    /// The names of the folders in this one, in the order of `readdir`. A link to a folder is no folder.
    fn folders(&self, path: &str) -> LocalFuture<io::Result<Vec<String>>> {
        let path = path.to_owned();
        let read = move || {
            let entries = read_dir_entries(&path)?.into_iter();
            Ok(entries.filter(|entry| entry.file_type.is_dir()).map(|entry| entry.name).collect())
        };
        Box::pin(async { crate::tasks::scan_work(read).await.unwrap_or_else(stopped) })
    }
}

fn stopped<T>(error: JoinError) -> io::Result<T> {
    Err(io::Error::other(error))
}

/// The engine does not run on this system, so it has no watch.
#[cfg(not(any(target_os = "linux", windows)))]
#[derive(Default)]
pub struct SystemWatch;

#[cfg(not(any(target_os = "linux", windows)))]
impl FileWatch for SystemWatch {
    fn watch(&self, _: &str, _: bool, _: OnEvent) -> io::Result<Watch> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// `acceptEvent(filename, event)`: the name, empty when there is none, and whether the event is `rename`.
pub type AcceptEvent = Rc<dyn Fn(&str, bool) -> bool>;

/// A path that the board watches.
#[derive(Clone)]
pub struct WatchedPath {
    pub path: String,
    /// The app whose sessions can change. `None`: the settings of the sources, so the next scan is a full one.
    pub source: Option<&'static str>,
    pub recursive: bool,
    /// The path can be missing: that is no failure.
    pub optional: bool,
    pub accepts: AcceptEvent,
}

impl From<WatchSpec> for WatchedPath {
    fn from(spec: WatchSpec) -> Self {
        Self {
            path: spec.path.clone(),
            source: spec.source,
            recursive: spec.recursive,
            optional: spec.optional,
            accepts: Rc::new(move |name, is_rename| spec.accepts(name, is_rename)),
        }
    }
}

/// The current paths. The call is made at the start of each reconcile.
pub type ReadWatchPaths = Rc<dyn Fn() -> LocalFuture<Result<Vec<WatchedPath>, LoadError>>>;

/// What the board must know of an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FolderChange {
    /// A file of this app changed.
    File(Option<&'static str>, FileChange),
    /// A watched root came, went, or moved, so the next scan starts with a full walk.
    Root,
}

/// `setTimeout`. It ends when the value goes away.
pub(crate) struct Timeout {
    _timer: Timer,
    due: Instant,
}

impl Timeout {
    pub(crate) fn new(delay_ms: f64, run: impl FnOnce() + 'static) -> Self {
        const MAX_DELAY_MS: f64 = 2_147_483_647.0;
        // Node.js runs a timer with a longer delay, also `Infinity`, after 1 ms.
        let delay_ms = if (1.0..=MAX_DELAY_MS).contains(&delay_ms) { delay_ms } else { 1.0 };
        // As in Node.js, a part of a millisecond does not count.
        let delay = Duration::from_millis(delay_ms as u64);
        Self { _timer: Timer::new(delay, run), due: Instant::now() + delay }
    }

    pub(crate) fn remaining(&self) -> Duration {
        self.due.saturating_duration_since(Instant::now())
    }
}

/// A watched path with the way to watch its folders.
struct Spec {
    watched: WatchedPath,
    /// `recursive` with one watch for each folder.
    is_manual: bool,
}

struct Attached {
    id: u64,
    signature: (f64, f64),
    spec: Rc<Spec>,
    _watch: Watch,
}

/// The paths with a failure: `true` is a real one, `false` a missing optional path.
#[derive(Default)]
struct Failures {
    paths: HashMap<String, bool>,
    /// The missing optional paths again, for the loads that run now.
    missing: Arc<Mutex<HashSet<String>>>,
}

impl Failures {
    fn missing(&self) -> MutexGuard<'_, HashSet<String>> {
        self.missing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&mut self, path: &str, is_real: bool) {
        self.remove(path);
        self.paths.insert(path.to_owned(), is_real);
        if !is_real {
            self.missing().insert(path.to_owned());
        }
    }

    fn remove(&mut self, path: &str) {
        self.paths.remove(path);
        self.missing().remove(path);
    }

    fn clear(&mut self) {
        self.paths.clear();
        self.missing().clear();
    }

    fn has_real(&self) -> bool {
        self.paths.values().any(|is_real| *is_real)
    }
}

/// The path, the source, `recursive`, and `optional`: another list of them needs a new walk.
type PathKey = (String, Option<&'static str>, bool, bool);

struct State {
    /// Every path has its watches, except missing optional ones.
    has_coverage: bool,
    /// Another number: what the last full scans read is not sure any more.
    epoch: u64,
    retry: Option<Timeout>,
    retry_due_ms: f64,
    reconcile: Option<Shared<Result<(), LoadError>>>,
    walked_at_ms: f64,
    walked_paths: Option<Vec<PathKey>>,
    failures: Failures,
    desired: HashSet<String>,
    /// The entries of watched folders that came or went.
    structure: OrderedMap<String, Rc<Spec>>,
    watches: OrderedMap<String, Attached>,
    last_id: u64,
    is_closed: bool,
}

pub(crate) struct Watchers {
    system: Rc<dyn FileWatch>,
    platform: Platform,
    now: Clock,
    paths: Option<ReadWatchPaths>,
    on_change: Box<dyn Fn(FolderChange)>,
    state: RefCell<State>,
}

impl Watchers {
    pub(crate) fn new(
        system: Rc<dyn FileWatch>,
        platform: Platform,
        now: Clock,
        paths: Option<ReadWatchPaths>,
        on_change: Box<dyn Fn(FolderChange)>,
    ) -> Rc<Self> {
        let state = State {
            has_coverage: false,
            epoch: 0,
            retry: None,
            retry_due_ms: f64::INFINITY,
            reconcile: None,
            walked_at_ms: f64::NEG_INFINITY,
            walked_paths: None,
            failures: Failures::default(),
            desired: HashSet::new(),
            structure: OrderedMap::default(),
            watches: OrderedMap::default(),
            last_id: 0,
            is_closed: false,
        };
        Rc::new(Self { system, platform, now, paths, on_change, state: RefCell::new(state) })
    }

    fn now_ms(&self) -> f64 {
        (self.now)() as f64
    }

    pub(crate) fn has_coverage(&self) -> bool {
        self.state.borrow().has_coverage
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.state.borrow().epoch
    }

    pub(crate) fn start_epoch(&self) {
        self.state.borrow_mut().epoch += 1;
    }

    pub(crate) fn has_structure_events(&self) -> bool {
        self.state.borrow().structure.len() > 0
    }

    pub(crate) fn is_reconciling(&self) -> bool {
        self.state.borrow().reconcile.is_some()
    }

    pub(crate) fn retry_timer(&self) -> Option<Duration> {
        self.state.borrow().retry.as_ref().map(Timeout::remaining)
    }

    /// What a trusted scan of this app gets.
    pub(crate) fn watch_state(&self, source: &str, changes: Vec<FileChange>) -> WatchState {
        let state = self.state.borrow();
        let of_source =
            || state.watches.ordered().into_iter().filter(|(_, attached)| attached.spec.watched.source == Some(source));
        let is_recursive = |spec: &Spec| spec.watched.recursive && !spec.is_manual;
        WatchState {
            changes,
            directories: of_source().map(|(path, _)| path.clone()).collect(),
            recursive: of_source()
                .filter(|(_, entry)| is_recursive(&entry.spec))
                .map(|(path, _)| path.clone())
                .collect(),
            missing_optional_roots: state.failures.missing.clone(),
        }
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.borrow_mut();
        state.is_closed = true;
        state.retry = None;
        close_watches(&mut state, |_, _| true);
    }

    fn on_event(self: &Rc<Self>, spec: &Rc<Spec>, target_path: &str, id: u64, event: WatchEvent) {
        if self.state.borrow().watches.get(target_path).is_none_or(|attached| attached.id != id) {
            return;
        }
        let (is_rename, name) = match event {
            WatchEvent::Change(name) => (false, name),
            WatchEvent::Rename(name) => (true, name),
            WatchEvent::Failed => {
                {
                    let mut state = self.state.borrow_mut();
                    state.watches.remove(target_path);
                    state.failures.set(&spec.watched.path, true);
                    state.has_coverage = false;
                    state.epoch += 1;
                }
                self.arm_retry();
                return self.source_changed(spec, true, None, &spec.watched.path);
            }
        };
        // The spec filter can drop a directory event, so structure work comes first.
        if let Some(name) = name.as_deref().filter(|_| is_rename) {
            self.structure_changed(spec, name, target_path);
        }
        self.source_changed(spec, is_rename, name.as_deref(), target_path);
    }

    fn source_changed(&self, spec: &Spec, is_rename: bool, name: Option<&str>, target_path: &str) {
        let (name, watched) = (name.unwrap_or_default(), &spec.watched);
        if self.state.borrow().is_closed || !(watched.accepts)(name, is_rename) {
            return;
        }
        let mut file_path = String::new();
        if !name.is_empty() {
            let joined = path::join(&[target_path, name]);
            file_path = path::resolve_here(&joined).unwrap_or(joined);
            // The watch path can be relative, for example below a relative `XDG_DATA_HOME`.
            let folder = path::resolve_here(target_path).unwrap_or_else(|_| path::normalize(target_path));
            if path::is_absolute(name) || !is_in_folder(&file_path, &folder) {
                return;
            }
        }
        if watched.source.is_none() {
            self.start_epoch();
        }
        (self.on_change)(FolderChange::File(watched.source, FileChange { file_path, index: is_rename }));
    }

    /// An entry came or went.
    fn structure_changed(&self, spec: &Rc<Spec>, name: &str, target_path: &str) {
        if self.state.borrow().is_closed {
            return;
        }
        let file_path = path::join(&[target_path, name]);
        // A removed or replaced watch root reports its own name; only a full walk can follow it, and a dirty scan starts that walk.
        if target_path == spec.watched.path && name == path::basename(target_path) {
            self.state.borrow_mut().walked_at_ms = f64::NEG_INFINITY;
            (self.on_change)(FolderChange::Root);
        }
        let mut state = self.state.borrow_mut();
        let waits_for_walk = state.walked_at_ms == f64::NEG_INFINITY;
        if !spec.is_manual || path::dirname(&file_path) != target_path || waits_for_walk {
            return;
        }
        if state.structure.len() >= MAX_STRUCTURE_EVENTS {
            state.structure = OrderedMap::default();
            state.walked_at_ms = f64::NEG_INFINITY;
        } else {
            *state.structure.get_or_insert_with(file_path, || spec.clone()) = spec.clone();
        }
    }

    /// A watch for one path. An old watch stays when it is of the same folder and app.
    async fn attach(self: &Rc<Self>, target_path: &str, spec: &Rc<Spec>, recursive: bool) -> io::Result<()> {
        if self.state.borrow().is_closed {
            return Ok(());
        }
        let WatchedInfo { signature, .. } = self.system.stat(target_path).await?;
        let id = {
            let mut state = self.state.borrow_mut();
            if state.is_closed {
                return Ok(());
            }
            state.desired.insert(target_path.to_owned());
            if let Some(previous) = state.watches.get(target_path) {
                if previous.signature == signature && previous.spec.watched.source == spec.watched.source {
                    return Ok(());
                }
                state.epoch += 1;
                state.watches.remove(target_path);
            }
            state.last_id += 1;
            state.last_id
        };
        let (watchers, event_spec, event_path) = (Rc::downgrade(self), spec.clone(), target_path.to_owned());
        let on_event = move |event| {
            if let Some(watchers) = watchers.upgrade() {
                watchers.on_event(&event_spec, &event_path, id, event);
            }
        };
        let watch = self.system.watch(target_path, recursive, Rc::new(on_event))?;
        let attached = Attached { id, signature, spec: spec.clone(), _watch: watch };
        self.state.borrow_mut().watches.get_or_insert_with(target_path.to_owned(), || attached);
        Ok(())
    }

    /// A watch for the folder and for each one below. An error leaves the watches that it made so far.
    async fn attach_directories(self: &Rc<Self>, target_path: &str, spec: &Rc<Spec>) -> io::Result<()> {
        let mut waiting = vec![target_path.to_owned()];
        while let Some(folder) = waiting.pop() {
            self.attach(&folder, spec, false).await?;
            let names = self.system.folders(&folder).await?;
            waiting.extend(names.iter().rev().map(|name| path::join(&[&folder, name])));
        }
        Ok(())
    }

    /// Follows the entries that came or went. `false` or an error: only a full walk can restore the coverage.
    async fn apply_structure(self: &Rc<Self>) -> io::Result<bool> {
        loop {
            // An event that comes during the loop has its turn too.
            let next = {
                let mut state = self.state.borrow_mut();
                let first = state.structure.ordered().first().map(|(path, spec)| ((*path).clone(), (*spec).clone()));
                if let Some((path, _)) = &first {
                    state.structure.remove(path);
                }
                first
            };
            let Some((target_path, spec)) = next else { break };
            let info = match self.system.stat(&target_path).await {
                Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => None,
                info => Some(info?),
            };
            if self.state.borrow().is_closed {
                return Ok(true);
            }
            if info.is_some_and(|info| info.is_folder) {
                self.attach_directories(&target_path, &spec).await?;
                continue;
            }
            let below = format!("{target_path}{}", path::SEP);
            close_watches(&mut self.state.borrow_mut(), |watched_path, _| {
                watched_path == target_path || watched_path.starts_with(&below)
            });
        }
        Ok(self.state.borrow().walked_at_ms != f64::NEG_INFINITY)
    }

    /// Brings the watches up to date. Only one runs at a time, and a later caller gets the same one. `None` after the close. `safety_walk`: a scan
    /// waits for it, so an old walk is made again.
    pub(crate) fn reconcile(self: &Rc<Self>, safety_walk: bool) -> Option<Shared<Result<(), LoadError>>> {
        {
            let state = self.state.borrow();
            if state.reconcile.is_some() || state.is_closed {
                return state.reconcile.clone();
            }
        }
        let paths = self.paths.as_ref().map(|paths| paths());
        let watchers = self.clone();
        let reconcile = Shared::spawn(async move {
            let work = async {
                let paths = match paths {
                    Some(paths) => paths.await?,
                    None => Vec::new(),
                };
                watchers.reconcile_paths(paths, safety_walk).await;
                Ok(())
            };
            let result = catch_panic(work).await.unwrap_or_else(|| Err(LoadError::new("The watches stopped.")));
            if result.is_err() {
                let mut state = watchers.state.borrow_mut();
                state.has_coverage = false;
                state.epoch += 1;
            }
            watchers.state.borrow_mut().reconcile = None;
            watchers.arm_retry();
            result
        });
        self.state.borrow_mut().reconcile = Some(reconcile.clone());
        Some(reconcile)
    }

    async fn reconcile_paths(self: &Rc<Self>, paths: Vec<WatchedPath>, safety_walk: bool) {
        let to_walk: Vec<PathKey> =
            paths.iter().map(|path| (path.path.clone(), path.source, path.recursive, path.optional)).collect();
        let can_reuse = {
            let mut state = self.state.borrow_mut();
            let is_same_list = state.walked_paths.as_ref() == Some(&to_walk);
            if state.walked_paths.is_some() && !is_same_list {
                state.epoch += 1;
            }
            let walk_age_ms = self.now_ms() - state.walked_at_ms;
            (state.has_coverage || !state.failures.paths.is_empty())
                && is_same_list
                && walk_age_ms >= 0.0
                && (!safety_walk || walk_age_ms < WALK_MS)
        };
        let reuse = can_reuse && self.apply_structure().await.unwrap_or(false);
        let failed_paths: HashSet<String> = {
            let mut state = self.state.borrow_mut();
            if (reuse && state.failures.paths.is_empty()) || state.is_closed {
                return;
            }
            if !reuse {
                state.walked_at_ms = self.now_ms();
                state.walked_paths = Some(to_walk);
                state.structure = OrderedMap::default();
                state.failures.clear();
            }
            let failed_paths = state.failures.paths.keys().cloned().collect::<HashSet<_>>();
            let is_healthy = |entry: &Attached| reuse && !failed_paths.contains(&entry.spec.watched.path);
            let healthy = state.watches.ordered().into_iter().filter(|(_, entry)| is_healthy(entry));
            state.desired = healthy.map(|(path, _)| path.clone()).collect();
            failed_paths
        };
        for watched in &paths {
            let root = &watched.path;
            if root.is_empty() || (reuse && !failed_paths.contains(root)) {
                continue;
            }
            self.state.borrow_mut().failures.remove(root);
            match self.attach_path(watched).await {
                // A new optional root had no events before its watch, so the next scan is full.
                Ok(()) if reuse && failed_paths.contains(root) => self.start_epoch(),
                Ok(()) => {}
                Err(error) => {
                    let is_missing = watched.optional && error.kind() == io::ErrorKind::NotFound;
                    self.state.borrow_mut().failures.set(root, !is_missing);
                }
            }
        }
        let mut state = self.state.borrow_mut();
        let (desired, is_closed) = (mem::take(&mut state.desired), state.is_closed);
        close_watches(&mut state, |path, _| is_closed || !desired.contains(path));
        state.has_coverage = !is_closed && !paths.is_empty() && !state.failures.has_real();
        if !state.has_coverage {
            state.epoch += 1;
        }
    }

    async fn attach_path(self: &Rc<Self>, watched: &WatchedPath) -> io::Result<()> {
        let root = &watched.path;
        let spec = |is_manual| Rc::new(Spec { watched: watched.clone(), is_manual });
        if !watched.recursive {
            return self.attach(root, &spec(false), false).await;
        }
        // Linux recursive watches cost one inotify watch per file; directory watches still report file appends.
        let was_manual = self.state.borrow().watches.get(root).is_some_and(|attached| attached.spec.is_manual);
        if self.platform != Platform::Linux && !was_manual {
            match self.attach(root, &spec(false), true).await {
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {}
                result => return result,
            }
        }
        self.attach_directories(root, &spec(true)).await
    }

    /// Real failures retry in 5 s, missing optional roots in 60 s; full coverage needs no timer.
    fn arm_retry(self: &Rc<Self>) {
        let mut state = self.state.borrow_mut();
        let delay_ms = if !state.has_coverage || state.failures.has_real() {
            RETRY_MS
        } else if !state.failures.paths.is_empty() {
            OPTIONAL_RETRY_MS
        } else {
            0.0
        };
        let due_ms = self.now_ms() + delay_ms;
        let is_needed = delay_ms > 0.0 && !state.is_closed;
        if state.retry.is_some() && is_needed && state.retry_due_ms <= due_ms {
            return;
        }
        state.retry = None;
        if is_needed {
            state.retry_due_ms = due_ms;
            let watchers = Rc::downgrade(self);
            state.retry = Some(Timeout::new(delay_ms, move || {
                if let Some(watchers) = watchers.upgrade() {
                    watchers.retry();
                }
            }));
        }
    }

    /// Also the first look at the paths.
    pub(crate) fn retry(self: &Rc<Self>) {
        self.state.borrow_mut().retry = None;
        // An error plans the next retry.
        self.reconcile(false);
    }
}

/// `!path.relative(folder, filePath).startsWith('..')` for two resolved paths: also a name in the folder that starts with `..` is outside for 1.26.0.
fn is_in_folder(file_path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches(path::SEP);
    let below = file_path.strip_prefix(folder);
    below.is_some_and(|below| {
        below.is_empty() || below.strip_prefix(path::SEP).is_some_and(|name| !name.starts_with(".."))
    })
}

fn close_watches(state: &mut State, is_closed: impl Fn(&str, &Attached) -> bool) {
    let entries = state.watches.ordered().into_iter();
    let closed: Vec<String> =
        entries.filter(|(path, entry)| is_closed(path, entry)).map(|(path, _)| path.clone()).collect();
    for path in closed {
        state.watches.remove(&path);
    }
}
