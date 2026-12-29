//! Made-up folders and watches, and a snapshot over them. No step waits for the system, so the made-up time is exact.

use std::collections::{BTreeMap, HashMap, HashSet};

use asb_core::path::{basename, dirname};

use super::*;

pub(super) type Log = Rc<RefCell<Vec<String>>>;

pub(super) struct WorldWatch {
    pub(super) path: String,
    pub(super) recursive: bool,
    pub(super) on_event: OnEvent,
    pub(super) is_open: Rc<Cell<bool>>,
}

/// The made-up folders and watches.
#[derive(Default)]
pub(super) struct World {
    /// Each call of the snapshot.
    pub(super) log: Log,
    /// The system can watch a folder with all folders below it.
    pub(super) is_native: bool,
    pub(super) inode: Cell<u32>,
    pub(super) folders: RefCell<BTreeMap<String, u32>>,
    pub(super) links: RefCell<HashSet<String>>,
    pub(super) faults: RefCell<HashMap<String, String>>,
    pub(super) has_watch_fault: Cell<bool>,
    pub(super) watches: RefCell<Vec<WorldWatch>>,
}

struct Handle(Log, String, Rc<Cell<bool>>);

impl Drop for Handle {
    fn drop(&mut self) {
        self.0.borrow_mut().push(format!("close {}", self.1));
        self.2.set(false);
    }
}

/// The path as the snapshot gives it: on Windows with `\`, and an absolute one with the drive.
pub(super) fn norm(path: &str) -> String {
    if path.starts_with('/') { asb_core::path::resolve_here(path).unwrap() } else { asb_core::path::normalize(path) }
}

fn is_below(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with(asb_core::path::SEP))
}

impl World {
    pub(super) fn next_inode(&self) -> u32 {
        self.inode.set(self.inode.get() + 1);
        self.inode.get()
    }

    /// Makes the folder and each one above it. `/w` itself never exists, as in the baseline.
    pub(super) fn make(&self, folder: &str) {
        let folder = norm(folder);
        let parent = dirname(&folder);
        if parent != folder
            && ![norm("/w"), ".".to_owned()].contains(&folder)
            && !self.folders.borrow().contains_key(&folder)
        {
            self.make(parent);
            self.folders.borrow_mut().insert(folder, self.next_inode());
        }
    }

    pub(super) fn remove(&self, folder: &str) {
        let folder = norm(folder);
        self.folders.borrow_mut().retain(|path, _| !is_below(path, &folder));
    }

    fn fault(&self, place: &str) -> io::Result<()> {
        match self.faults.borrow().get(place).map(String::as_str) {
            Some("EACCES") => Err(io::ErrorKind::PermissionDenied.into()),
            Some("ENOTDIR") => Err(io::ErrorKind::NotADirectory.into()),
            Some(_) => Err(io::ErrorKind::NotFound.into()),
            None => Ok(()),
        }
    }

    /// The numbers of `stat` and `readdir` since the last call.
    pub(super) fn looks(&self) -> [usize; 2] {
        let log = self.log.take();
        ["stat ", "readdir "].map(|call| log.iter().filter(|line| line.starts_with(call)).count())
    }

    /// The paths that have a watch now.
    pub(super) fn open(&self) -> Vec<String> {
        let watches = self.watches.borrow();
        let mut paths: Vec<String> =
            watches.iter().filter(|watch| watch.is_open.get()).map(|watch| watch.path.clone()).collect();
        paths.sort();
        paths
    }

    /// The last watch of the path that is open.
    pub(super) fn on_event(&self, path: &str) -> OnEvent {
        let path = norm(path);
        let watches = self.watches.borrow();
        let watch = watches.iter().rev().find(|watch| watch.path == path && watch.is_open.get());
        watch.unwrap_or_else(|| panic!("no watch of {path}")).on_event.clone()
    }

    pub(super) fn change(&self, path: &str, name: &str) {
        self.on_event(path)(WatchEvent::Change(Some(name.to_owned())));
    }

    pub(super) fn rename(&self, path: &str, name: &str) {
        self.on_event(path)(WatchEvent::Rename(Some(name.to_owned())));
    }
}

impl FileWatch for World {
    fn watch(&self, path: &str, recursive: bool, on_event: OnEvent) -> io::Result<Watch> {
        self.log.borrow_mut().push(format!("watch {path} {recursive}"));
        if self.has_watch_fault.get() {
            return Err(io::ErrorKind::StorageFull.into());
        }
        if recursive && !self.is_native {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let is_open = Rc::new(Cell::new(true));
        let watch = WorldWatch { path: path.to_owned(), recursive, on_event, is_open: is_open.clone() };
        self.watches.borrow_mut().push(watch);
        Ok(Box::new(Handle(self.log.clone(), path.to_owned(), is_open)))
    }

    fn stat(&self, path: &str) -> LocalFuture<io::Result<WatchedInfo>> {
        self.log.borrow_mut().push(format!("stat {path}"));
        let inode = self.folders.borrow().get(path).copied();
        let info = inode.map(|inode| WatchedInfo { signature: (7.0, inode.into()), is_folder: true });
        let result = self.fault(path).and(info.ok_or_else(|| io::ErrorKind::NotFound.into()));
        Box::pin(async { result })
    }

    fn folders(&self, path: &str) -> LocalFuture<io::Result<Vec<String>>> {
        self.log.borrow_mut().push(format!("readdir {path}"));
        let folders = self.folders.borrow();
        let below = folders.keys().filter(|folder| dirname(folder) == path);
        let names =
            below.filter(|folder| !self.links.borrow().contains(*folder)).map(|folder| basename(folder).to_owned());
        let names = if folders.contains_key(path) { Ok(names.collect()) } else { Err(io::ErrorKind::NotFound.into()) };
        let result = self.fault(&format!("{path}/")).and(names);
        Box::pin(async { result })
    }
}

/// The milliseconds until each timer of `Activity`.
pub(super) fn timers_of(snapshot: &Snapshot) -> [Option<i64>; 4] {
    snapshot.activity().timers.map(|timer| timer.map(|left| left.as_millis().try_into().unwrap()))
}

/// The next timer in this time, with its number in `Activity`.
pub(super) fn next_timer(snapshot: &Snapshot, within_ms: i64) -> Option<(i64, usize)> {
    let timers = timers_of(snapshot).into_iter().enumerate();
    timers.filter_map(|(kind, left)| Some((left?, kind))).min().filter(|(left, _)| *left <= within_ms)
}

pub(super) async fn advance_time(wait_ms: i64) {
    tokio::time::advance(Duration::from_millis(wait_ms.try_into().unwrap())).await;
}

pub(super) type LoadResult = Result<Board, LoadError>;

pub(super) fn ready(result: LoadResult) -> LocalFuture<LoadResult> {
    Box::pin(async { result })
}

/// The start of one scan.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ScanStart {
    /// After the start of the engine.
    pub(super) at_ms: i64,
    /// The paths with a watch.
    pub(super) open: Vec<String>,
    /// A full scan of Codex, and of Claude.
    pub(super) full: [bool; 2],
}

/// A snapshot over a `World`.
pub(super) struct Engine {
    pub(super) world: Rc<World>,
    pub(super) clock: TestClock,
    pub(super) snapshot: Snapshot,
    pub(super) paths: Rc<RefCell<Vec<WatchedPath>>>,
    /// The paths cannot be read now.
    pub(super) has_paths_fault: Rc<Cell<bool>>,
    /// The reads of the paths.
    pub(super) path_reads: Rc<Cell<usize>>,
    pub(super) scans: Rc<RefCell<Vec<ScanStart>>>,
    /// `<source> <path> <index>` of each changed file.
    pub(super) hints: Log,
}

impl Engine {
    /// `load` gets the time and what it can trust.
    pub(super) fn new(
        world: World,
        paths: Vec<WatchedPath>,
        load: impl Fn(i64, SourceScans) -> LocalFuture<LoadResult> + 'static,
        change: impl FnOnce(&mut SnapshotOptions),
    ) -> Self {
        let (world, clock) = (Rc::new(world), TestClock::at(NOW));
        let (paths, scans) = (Rc::new(RefCell::new(paths)), Rc::<RefCell<Vec<ScanStart>>>::default());
        let (hints, path_reads) = (Log::default(), Rc::<Cell<usize>>::default());
        let has_paths_fault = Rc::<Cell<bool>>::default();
        let board = {
            let (world, clock, scans) = (world.clone(), clock.clone(), scans.clone());
            move |trusted: SourceScans| {
                let full = [trusted.codex.is_none(), trusted.claude.is_none()];
                scans.borrow_mut().push(ScanStart { at_ms: clock.now() - NOW, open: world.open(), full });
                load(clock.now(), trusted)
            }
        };
        let mut options = SnapshotOptions::new(&Env::new(), world.clone(), clock.clock(), Rc::new(board));
        options.platform = Platform::Linux;
        let hint_log = hints.clone();
        options.source_changed = Box::new(move |source, change| {
            hint_log.borrow_mut().push(format!("{source} {} {}", change.file_path, change.index));
        });
        let (read_paths, reads, has_fault) = (paths.clone(), path_reads.clone(), has_paths_fault.clone());
        options.watch_paths = Some(Rc::new(move || {
            reads.set(reads.get() + 1);
            let fault = has_fault.get().then(|| LoadError::new("Source registry unavailable"));
            let paths = fault.map_or_else(|| Ok(read_paths.borrow().clone()), Err);
            Box::pin(async { paths })
        }));
        change(&mut options);
        let snapshot = Snapshot::new(options);
        Self { world, clock, snapshot, paths, has_paths_fault, path_reads, scans, hints }
    }

    /// Starts the watches, and the scans of a service.
    pub(super) async fn start(self) -> Self {
        self.snapshot.start();
        settle().await;
        self.world.log.take();
        self
    }

    pub(super) async fn load(&self) -> SharedBoard {
        self.snapshot.load(false).await.unwrap()
    }

    pub(super) fn loads(&self) -> usize {
        self.scans.borrow().len()
    }

    /// The times of the scans after the start.
    pub(super) fn scan_times(&self) -> Vec<i64> {
        self.scans.borrow().iter().map(|scan| scan.at_ms).collect()
    }

    /// The delay of the retry timer of the watches.
    pub(super) fn retry(&self) -> Option<i64> {
        timers_of(&self.snapshot)[1]
    }

    /// The time goes on, and each timer runs at its time.
    pub(super) async fn time(&self, mut wait_ms: i64) {
        settle().await;
        for _ in 0..10_000 {
            let Some((left, _)) = next_timer(&self.snapshot, wait_ms) else {
                self.clock.add(wait_ms);
                return advance_time(wait_ms).await;
            };
            // The clock is right before the timer runs.
            self.clock.add(left);
            advance_time(left).await;
            settle().await;
            wait_ms -= left;
        }
        panic!("the timers do not end");
    }

    /// The retry of the watches.
    pub(super) async fn time_of_retry(&self) {
        self.time(self.retry().unwrap()).await;
    }
}

pub(super) fn watched(path: &str, source: &'static str) -> WatchedPath {
    WatchedPath {
        path: norm(path),
        source: Some(source),
        recursive: false,
        optional: false,
        accepts: Rc::new(|_, _| true),
    }
}
