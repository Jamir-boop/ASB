//! What the engine and a session reader give each other: the source, the trust of the file watchers in this scan, and the threads.
//! The engine calls the readers of one scan in parallel in `spawn_blocking`, and uses the results in the order of the sources.

use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;
use regex::Regex;

use crate::data_cache::StatSignature;
use crate::path;
use crate::platform::Platform;
use crate::process::error_code;
use crate::runtime_text::sqlite_message;
use crate::thread::Threads;

/// The part of an app source that a reader needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ReaderSource {
    /// The ID of the app source.
    pub id: String,
    /// The JSON text of the app source with its number and count (`JSON.stringify(source)`): with another one, a reader keeps no load of it.
    pub settings: String,
    /// The folder of the app: the Codex home, the Claude app folder, or the data folder of OpenCode, agy, Pi, or mcode.
    pub data_dir: String,
    /// Claude only: the transcript folder.
    pub projects_dir: String,
    /// The owner of cached reads (`sourceCacheScope`): `data_dir`, and for Claude `data_dir`, a NUL, and `projects_dir`.
    pub cache_scope: String,
}

/// The state of a session store. The engine shows a store as missing only for `installed: false`, or for a load that fails with ENOENT. An installed
/// store with `Missing` (an empty session folder next to a CLI session) or `Desktop` is ready.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProviderStatus {
    #[default]
    Ready,
    Warning,
    Error,
    Missing,
    /// The claude.ai cache of the Claude app.
    Desktop,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderState {
    pub installed: bool,
    pub status: ProviderStatus,
    /// The text of a warning; empty for the text of the engine.
    pub message: String,
    pub thread_count: Option<usize>,
    /// Claude: the session files that could not be read.
    pub metadata_read_errors: Option<usize>,
}

/// An installed store with no problem, which is also what a reader without a state (Codex) means.
impl Default for ProviderState {
    fn default() -> Self {
        Self {
            installed: true,
            status: ProviderStatus::Ready,
            message: String::new(),
            thread_count: None,
            metadata_read_errors: None,
        }
    }
}

/// The result of one load.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Loaded {
    pub provider: ProviderState,
    pub threads: Threads,
}

/// A load that failed. `ENOENT` shows the source as missing, and every other error as an error.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadError {
    pub message: String,
    /// The error code of Node.js, if the error has one.
    pub code: Option<String>,
}

impl LoadError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None }
    }

    pub fn is_missing(&self) -> bool {
        self.code.as_deref() == Some("ENOENT")
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LoadError {}

impl From<io::Error> for LoadError {
    fn from(error: io::Error) -> Self {
        let code = Some(error_code(&error)).filter(|code| !code.is_empty());
        Self { code, message: error.to_string() }
    }
}

impl From<rusqlite::Error> for LoadError {
    fn from(error: rusqlite::Error) -> Self {
        Self::new(sqlite_message(&error))
    }
}

/// A session reader. It keeps its caches itself, behind its own lock: two sources of one provider can load at the same time. The engine gives the
/// changes of watched files to `invalidate` before the first load of a scan, never during one (`src/dashboard-snapshot.mjs:301`). Only a change of
/// the sources (`src/switchboard.mjs:2101`) can call it at any time. A read that began before an `invalidate` must not put its result in a cache after it, so
/// keep a generation number next to the cache and compare it before the save.
pub trait SourceReader: Send + Sync {
    /// Reads the sessions of one source.
    fn load(&self, source: &ReaderSource, scan: &FileScan, now_ms: i64) -> Result<Loaded, LoadError>;

    /// A watched file changed, or `None` when it is not known which one.
    fn invalidate(&self, change: Option<&FileChange>);

    /// Drops the cached reads of every source that is not in `sources`, the sources that are on.
    fn retain_sources(&self, sources: &[ReaderSource]);

    /// Drops the kept loads of every source that is not in `source_ids`: the sources of this reader, and all that are off. The engine calls it at the
    /// start of each scan.
    fn retain_kept_loads(&self, _source_ids: &[String]) {}
}

/// What a reader keeps of each source for its next load (`loaderCache` of `src/switchboard.mjs`).
pub(crate) struct KeptBySource<T> {
    /// The settings of the source at its last load, and what the reader keeps of it, by source ID.
    sources: Mutex<HashMap<String, (String, T)>>,
}

impl<T> Default for KeptBySource<T> {
    fn default() -> Self {
        Self { sources: Mutex::default() }
    }
}

impl<T: Default> KeptBySource<T> {
    /// Gives what the reader keeps of a source: nothing after a change of its settings.
    pub fn of<R>(&self, source_id: &str, settings: &str, use_kept: impl FnOnce(&mut T) -> R) -> R {
        let mut sources = lock(&self.sources);
        let (kept_settings, kept) = sources.entry(source_id.to_owned()).or_default();
        if kept_settings != settings {
            (*kept_settings, *kept) = (settings.to_owned(), T::default());
        }
        use_kept(kept)
    }

    pub fn retain(&self, source_ids: &[String]) {
        lock(&self.sources).retain(|id, _| source_ids.contains(id));
    }
}

/// One change that a watcher reported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileChange {
    /// Empty when the watcher gave no name.
    pub file_path: String,
    /// The watcher saw a file come or go, so a folder index is old too.
    pub index: bool,
}

/// What the watchers of one provider know at the start of a scan that they can speed up.
#[derive(Clone, Debug, Default)]
pub struct WatchState {
    /// The changes since the last scan.
    pub changes: Vec<FileChange>,
    /// The watched folders of the provider, and the ones whose watch also covers every folder below.
    pub directories: Vec<String>,
    pub recursive: Vec<String>,
    /// The optional roots of the engine that are missing now (`dashboardWatchFailures.get(root) === false`). A watched root is not in it, and a root
    /// with another failure too. It is the live set of the engine, which each call reads: a folder that appears during a scan, and that the engine
    /// then watches, counts from that moment on.
    pub missing_optional_roots: Arc<Mutex<HashSet<String>>>,
}

/// The files that a scan looked at, in the order of the first look, with their state then.
pub type StatusFiles = IndexMap<String, StatSignature>;

/// The state of a file that a load looked at.
struct Look {
    signature: StatSignature,
    /// The source whose kept load gave this state; `None` for a look in this scan.
    kept_by: Option<usize>,
}

/// When a load of a scan runs. The loads of 1.26.0 share one thread: every kept load gives its files before another source reads its first one, and
/// the kept loads of a stage come in the order of the sources. Here the sources run at the same time, so this order comes from the stage and the
/// place of the source, not from the time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// The first load of a source: a kept one.
    #[default]
    Kept,
    /// The kept CLI load of a Claude source that read no desktop session: they came from a kept load, or the app has no session folder.
    AfterKept,
    /// The first load of a source that reads files.
    Read,
    /// The CLI load of a Claude source that read its desktop sessions.
    AfterRead,
}

pub const STAGES: usize = Stage::AfterRead as usize + 1;

/// The files that a scan looked at up to a stage. A load that keeps it also gets the files that another source of the stage looks at later.
#[derive(Clone, Default)]
pub struct SeenFiles {
    stages: Arc<[Mutex<IndexMap<String, Look>>; STAGES]>,
    last_stage: Stage,
}

impl SeenFiles {
    /// A look in the scan wins against a kept state, and a kept state of an early stage against a later one.
    pub fn files(&self) -> StatusFiles {
        let mut files = StatusFiles::new();
        for stage in &self.stages[..=self.last_stage as usize] {
            for (file_path, look) in lock(stage).iter() {
                if look.kept_by.is_none() || !files.contains_key(file_path) {
                    files.insert(file_path.clone(), look.signature);
                }
            }
        }
        files
    }
}

/// One scan of one provider group (Codex, or all others), which its sources share: which reads can be reused, which files the scan
/// looked at, and the reads that two loaders both need. A clone is the same scan.
#[derive(Clone, Default)]
pub struct FileScan {
    trusted: Option<Arc<TrustedScan>>,
    seen: SeenFiles,
    source: usize,
    shared: Arc<Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>>,
}

struct TrustedScan {
    reuse: ReuseCheck,
    changes: Vec<FileChange>,
    missing_optional_roots: Arc<Mutex<HashSet<String>>>,
}

/// No code panics with these locks in a state that a later reader must not see.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FileScan {
    /// A full scan: every file is looked at again.
    pub fn untrusted() -> Self {
        Self::default()
    }

    /// A scan that trusts the watchers.
    pub fn trusted(state: WatchState, platform: Platform) -> Self {
        let WatchState { changes, directories, recursive, missing_optional_roots } = state;
        let changed: Vec<String> = changes.iter().map(|change| change.file_path.clone()).collect();
        let reuse = ReuseCheck::new(platform, &changed, &directories, &recursive);
        Self { trusted: Some(Arc::new(TrustedScan { reuse, changes, missing_optional_roots })), ..Self::default() }
    }

    /// The scan for the loads of the source at this place in the list of the engine.
    pub fn of_source(&self, source: usize) -> Self {
        Self { source, ..self.clone() }
    }

    /// The scan for a load of this source at a later stage.
    pub fn at_stage(&self, stage: Stage) -> Self {
        Self { seen: SeenFiles { last_stage: stage, ..self.seen.clone() }, ..self.clone() }
    }

    pub fn stage(&self) -> Stage {
        self.seen.last_stage
    }

    /// The place of the source in the list of the engine.
    pub fn source(&self) -> usize {
        self.source
    }

    /// The last read of this file is still right: a watcher covers it, and it did not change.
    pub fn can_reuse(&self, file_path: &str) -> bool {
        self.trusted.as_ref().is_some_and(|scan| scan.reuse.can_reuse(file_path))
    }

    /// No file in this folder changed. An optional folder that is missing has no change.
    pub fn unchanged(&self, root: &str) -> bool {
        self.unchanged_except(root, |_| false)
    }

    /// `unchanged`, but a change for which `ignore` is true does not count.
    pub fn unchanged_except(&self, root: &str, ignore: impl Fn(&FileChange) -> bool) -> bool {
        self.trusted.as_ref().is_some_and(|scan| {
            (scan.reuse.can_reuse(root) || lock(&scan.missing_optional_roots).contains(root))
                && !scan.changes.iter().any(|change| is_in(&change.file_path, root) && !ignore(change))
        })
    }

    /// The scan looked at this file. The engine checks the files of the active sessions again between two scans.
    pub fn note_status_file(&self, file_path: &str, signature: StatSignature) {
        self.looks().insert(file_path.to_owned(), Look { signature, kept_by: None });
    }

    /// The same for a kept load, whose signature is older than one that this scan has. Of two kept loads, the one of the first source counts.
    pub fn note_kept_status_file(&self, file_path: &str, signature: StatSignature) {
        let mut looks = self.looks();
        if looks.get(file_path).is_none_or(|look| look.kept_by.is_some_and(|source| self.source < source)) {
            looks.insert(file_path.to_owned(), Look { signature, kept_by: Some(self.source) });
        }
    }

    fn looks(&self) -> MutexGuard<'_, IndexMap<String, Look>> {
        lock(&self.seen.stages[self.seen.last_stage as usize])
    }

    /// Every file until now.
    pub fn status_files(&self) -> StatusFiles {
        SeenFiles { last_stage: Stage::AfterRead, ..self.seen.clone() }.files()
    }

    /// The files of the scan until this stage, for a load that keeps them.
    pub fn seen_files(&self) -> SeenFiles {
        self.seen.clone()
    }

    /// The one value of this type in the scan (`registryReads`), so that two loaders do one read together. `T` has its own lock.
    pub fn shared<T: Any + Default + Send + Sync>(&self) -> Arc<T> {
        let value = lock(&self.shared).entry(TypeId::of::<T>()).or_insert_with(|| Arc::new(T::default())).clone();
        value.downcast().unwrap_or_else(|_| unreachable!("the key is the type of the value"))
    }
}

/// `path` is `folder` or below it.
fn is_in(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with(path::SEP))
}

/// The reuse check of one trusted scan: true for a path that is inside no changed hint and is a watched folder, a file in one, or a path
/// below a recursive watch root.
struct ReuseCheck {
    platform: Platform,
    changed: Vec<String>,
    directories: HashSet<String>,
    recursive: Vec<String>,
    /// Each path gets its answer once per scan.
    answers: Mutex<HashMap<String, bool>>,
}

impl ReuseCheck {
    fn new(platform: Platform, changed: &[String], directories: &[String], recursive: &[String]) -> Self {
        let keys = |paths: &[String]| paths.iter().map(|path| watch_key(path, platform)).collect::<Vec<_>>();
        Self {
            platform,
            changed: keys(changed),
            directories: keys(directories).into_iter().collect(),
            recursive: keys(recursive).into_iter().map(|root| format!("{root}{}", path::SEP)).collect(),
            answers: Mutex::default(),
        }
    }

    fn can_reuse(&self, file_path: &str) -> bool {
        if let Some(answer) = lock(&self.answers).get(file_path) {
            return *answer;
        }
        let target = watch_key(file_path, self.platform);
        let answer = !self.changed.iter().any(|hint| is_in(&target, hint))
            && (self.directories.contains(&target)
                || self.directories.contains(path::dirname(&target))
                || self.recursive.iter().any(|prefix| target.starts_with(prefix)));
        lock(&self.answers).insert(file_path.to_owned(), answer);
        answer
    }
}

/// The readers join their paths from resolved roots, so on POSIX a normal absolute path is its own key; Windows keys are in lower case.
fn watch_key(file_path: &str, platform: Platform) -> String {
    /// A `.` or `..` part, a double separator, or a separator at the end: `path.resolve` changes such a path.
    static NOT_NORMAL_POSIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"//|/\.\.?(?:/|$)|./$").expect("a constant pattern"));
    // An absolute path needs no process folder, which can be gone.
    let resolve = || path::resolve_here(file_path).unwrap_or_else(|_| path::normalize(file_path));
    if platform.is_windows() {
        resolve().to_lowercase()
    } else if file_path.starts_with('/') && !NOT_NORMAL_POSIX.is_match(file_path) {
        file_path.to_owned()
    } else {
        resolve()
    }
}
