//! The files of the Claude folders: the session files of the app and the transcripts of the projects folder, with the caches of their
//! stats, contents, and lists.

use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::lifecycle::MAX_ENTRIES;
use super::{is_inside, lock};
use crate::data_cache::{SourceCache, StatSignature, path_signature, remember_bounded};
use crate::folder::read_dir_entries;
use crate::js;
use crate::path;
use crate::reader::{FileChange, FileScan};
use crate::runtime_text::read_text;

/// The folder of the session files in the app folder.
const SESSIONS_FOLDER: &str = "claude-code-sessions";
const MAX_INDEXED_ROOTS: usize = 32;

/// The fields of a Desktop session file that ASB reads. The cache keeps only these (a file has about 90 KB of others), and nested `metadata`,
/// `spawnedFrom`, and `sessionSettings` keep only their listed fields. A reader of a new field must add its name here.
pub const CLAUDE_SESSION_FIELDS: [&str; 18] = [
    "sessionId",
    "id",
    "cliSessionId",
    "originCwd",
    "cwd",
    "lastActivityAt",
    "createdAt",
    "title",
    "name",
    "displayName",
    "conversationTitle",
    "model",
    "effort",
    "isArchived",
    "priorCliSessionIds",
    "bridgeSessionIds",
    "permissionMode",
    "completedTurns",
];
pub const CLAUDE_SESSION_METADATA_FIELDS: [&str; 2] = ["title", "name"];
pub const CLAUDE_SESSION_SPAWNED_FIELDS: [&str; 1] = ["btw"];
pub const CLAUDE_SESSION_SETTINGS_FIELDS: [&str; 1] = ["ultracode"];

fn pick_fields(source: &Value, names: &[&str]) -> Map<String, Value> {
    names.iter().filter_map(|name| Some(((*name).to_owned(), source.get(name)?.clone()))).collect()
}

/// Not an object (for example `null`): the value stays, so the readers fail or skip the file.
pub fn pick_claude_session(session: &Value) -> Value {
    let is_object = |value: &&Value| js::is_object(value) || value.is_array();
    if !is_object(&session) {
        return session.clone();
    }
    let mut picked = pick_fields(session, &CLAUDE_SESSION_FIELDS);
    for (name, fields) in [
        ("metadata", &CLAUDE_SESSION_METADATA_FIELDS[..]),
        ("spawnedFrom", &CLAUDE_SESSION_SPAWNED_FIELDS[..]),
        ("sessionSettings", &CLAUDE_SESSION_SETTINGS_FIELDS[..]),
    ] {
        if let Some(nested) = session.get(name).filter(is_object) {
            picked.insert(name.to_owned(), pick_fields(nested, fields).into());
        }
    }
    picked.into()
}

pub(super) fn sessions_folder(app_dir: &str) -> String {
    path::join(&[app_dir, SESSIONS_FOLDER])
}

/// A file with the stat that its list has.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexedFile {
    pub file_path: String,
    pub stat: StatSignature,
}

type FileList = Arc<Vec<Arc<IndexedFile>>>;
type FilesByKey = HashMap<String, Vec<Arc<IndexedFile>>>;
/// An index read that runs now or that a scan did, for each load that needs it.
type IndexRead = Arc<OnceLock<Arc<ProjectIndex>>>;

struct FileIndex {
    files: FileList,
    directories: Vec<(String, StatSignature)>,
}

/// The transcripts below one projects folder.
#[derive(Debug, Default)]
pub struct ProjectIndex {
    /// Root transcripts by session ID; the logs of subagents and workflow runs by path.
    pub files: IndexMap<String, Arc<IndexedFile>>,
    /// The sessions with two or more root transcripts. The app copies a transcript into the new project folder when it moves a session into a
    /// worktree, and the old copy stays.
    pub root_copies: FilesByKey,
    /// The logs of the own `subagents` folder of each root transcript, by its path.
    pub subagents_by_session: FilesByKey,
    /// The logs of a project folder by `<folder>\n<agent ID>` and `<folder>\nworkflows/<run ID>`.
    pub agent_logs: FilesByKey,
    source_files: FileList,
}

struct Caches {
    stats: SourceCache<StatSignature>,
    sessions: SourceCache<(StatSignature, Arc<Value>)>,
    file_indexes: IndexMap<String, Arc<FileIndex>>,
    project_indexes: IndexMap<String, Arc<ProjectIndex>>,
    /// The running index reads by projects folder.
    index_reads: HashMap<String, IndexRead>,
    /// A list from before a change of this number does not go into the cache.
    index_generation: u64,
    /// The same for a stat and for the content of a session file.
    change_generation: u64,
    source_roots: HashSet<String>,
}

pub(super) struct ClaudeFiles {
    caches: Mutex<Caches>,
    index_hits: AtomicU64,
}

/// The project indexes of one scan: the desktop loader and the CLI loader check the folders of one projects folder once.
#[derive(Default)]
struct IndexReads(Mutex<HashMap<(String, String), IndexRead>>);

/// Which files a list has.
#[derive(Clone, Copy)]
enum FileKind {
    Session,
    Transcript,
}

impl FileKind {
    fn has(self, folder: &str, name: &str) -> bool {
        match self {
            // waiting-input/ holds the messages that wait for a busy session under its ID: not a session record.
            Self::Session => is_session_file_name(name) && path::basename(folder) != "waiting-input",
            Self::Transcript => name.ends_with(".jsonl"),
        }
    }
}

/// `^local_.*\.json$`
fn is_session_file_name(name: &str) -> bool {
    name.strip_prefix("local_")
        .and_then(|name| name.strip_suffix(".json"))
        .is_some_and(|id| !id.contains(['\n', '\r', '\u{2028}', '\u{2029}']))
}

impl Default for ClaudeFiles {
    fn default() -> Self {
        Self {
            caches: Mutex::new(Caches {
                stats: SourceCache::new(MAX_ENTRIES * 2),
                sessions: SourceCache::new(MAX_ENTRIES),
                file_indexes: IndexMap::new(),
                project_indexes: IndexMap::new(),
                index_reads: HashMap::new(),
                index_generation: 0,
                change_generation: 0,
                source_roots: HashSet::new(),
            }),
            index_hits: AtomicU64::new(0),
        }
    }
}

impl ClaudeFiles {
    pub fn index_hits(&self) -> u64 {
        self.index_hits.load(Ordering::Relaxed)
    }

    fn count_index_hit(&self) {
        self.index_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// The stat of a file: the kept one while the watchers of the scan saw no change of it.
    pub fn stat(&self, file_path: &str, scan: &FileScan, cache_scope: &str) -> io::Result<StatSignature> {
        let (cached, generation) = {
            let mut caches = lock(&self.caches);
            (caches.stats.get(file_path, cache_scope, None), caches.change_generation)
        };
        let signature = match cached.filter(|_| scan.can_reuse(file_path)) {
            Some(cached) => cached,
            None => {
                let read = path_signature(file_path);
                let mut caches = lock(&self.caches);
                match &read {
                    Err(_) => drop(caches.stats.delete(file_path)),
                    Ok(signature) if caches.change_generation == generation => {
                        caches.stats.remember(file_path, *signature, cache_scope, None);
                    }
                    Ok(_) => {}
                }
                read?
            }
        };
        scan.note_status_file(file_path, signature);
        Ok(signature)
    }

    /// The picked fields of a session file whose current stat is `signature`.
    pub fn read_session(
        &self,
        file_path: &str,
        signature: StatSignature,
        cache_scope: &str,
    ) -> Result<Arc<Value>, Box<dyn Error + Send + Sync>> {
        let generation = {
            let mut caches = lock(&self.caches);
            if let Some((cached, session)) = caches.sessions.get(file_path, cache_scope, None)
                && cached == signature
            {
                return Ok(session);
            }
            caches.change_generation
        };
        let session = js::parse(&read_text(file_path)?)?;
        let session = Arc::new(pick_claude_session(&session));
        let mut caches = lock(&self.caches);
        if caches.change_generation == generation {
            caches.sessions.remember(file_path, (signature, session.clone()), cache_scope, None);
        }
        Ok(session)
    }

    /// The newest session files of an app folder, and the count of the folders and files that could not be read.
    pub fn recent_sessions(
        &self,
        root: &str,
        max_count: usize,
        scan: &FileScan,
        cache_scope: &str,
    ) -> (Vec<Arc<IndexedFile>>, usize) {
        let mut errors = 0;
        let files = self.indexed_files(root, FileKind::Session, &mut errors, scan, cache_scope);
        let mut files = Arc::unwrap_or_clone(files);
        sort_newest_first(&mut files);
        files.truncate(max_count);
        (files, errors)
    }

    /// The files of one kind below `root`. The last list is used again while no folder changed. The session files then get a new stat; a
    /// transcript gets one when it is read.
    fn indexed_files(
        &self,
        root: &str,
        kind: FileKind,
        errors: &mut usize,
        scan: &FileScan,
        cache_scope: &str,
    ) -> FileList {
        let (cached, generation) = {
            let caches = lock(&self.caches);
            (caches.file_indexes.get(root).cloned(), caches.index_generation)
        };
        let is_unchanged = |(directory, signature): &(String, StatSignature)| {
            scan.can_reuse(directory) || path_signature(directory).is_ok_and(|current| current == *signature)
        };
        if let Some(cached) = cached.filter(|cached| cached.directories.iter().all(is_unchanged)) {
            if matches!(kind, FileKind::Transcript) {
                return cached.files.clone();
            }
            let mut files = Vec::with_capacity(cached.files.len());
            for file in cached.files.iter() {
                match self.stat(&file.file_path, scan, cache_scope) {
                    Ok(stat) if stat == file.stat => files.push(file.clone()),
                    Ok(stat) => files.push(Arc::new(IndexedFile { file_path: file.file_path.clone(), stat })),
                    Err(_) => *errors += 1,
                }
            }
            return Arc::new(files);
        }
        let mut walk =
            Walk { reader: self, kind, scan, cache_scope, files: Vec::new(), directories: Vec::new(), errors: 0 };
        walk.run(root);
        let Walk { mut files, directories, errors: walk_errors, .. } = walk;
        // Session files with the same time keep their order of this list, also after later writes.
        if matches!(kind, FileKind::Session) {
            sort_newest_first(&mut files);
        }
        let files = Arc::new(files);
        *errors += walk_errors;
        let mut caches = lock(&self.caches);
        if generation == caches.index_generation {
            if walk_errors == 0 {
                let index = Arc::new(FileIndex { files: files.clone(), directories });
                remember_bounded(&mut caches.file_indexes, root.to_owned(), index, MAX_INDEXED_ROOTS);
            } else {
                caches.file_indexes.shift_remove(root);
            }
        }
        files
    }

    /// The transcripts of a projects folder, checked once for each scan.
    pub fn project_index(&self, projects_dir: &str, scan: &FileScan, cache_scope: &str) -> Arc<ProjectIndex> {
        let reads = scan.shared::<IndexReads>();
        let read = lock(&reads.0).entry((projects_dir.to_owned(), cache_scope.to_owned())).or_default().clone();
        read.get_or_init(|| self.read_project_index(projects_dir, scan, cache_scope)).clone()
    }

    fn read_project_index(&self, projects_dir: &str, scan: &FileScan, cache_scope: &str) -> Arc<ProjectIndex> {
        let (read, is_shared) = {
            let mut caches = lock(&self.caches);
            match caches.index_reads.get(projects_dir) {
                Some(read) => (read.clone(), true),
                None => {
                    let read = IndexRead::default();
                    caches.index_reads.insert(projects_dir.to_owned(), read.clone());
                    (read, false)
                }
            }
        };
        if is_shared {
            self.count_index_hit();
        }
        let index = read.get_or_init(|| self.build_project_index(projects_dir, scan, cache_scope)).clone();
        if !is_shared {
            let mut caches = lock(&self.caches);
            if caches.index_reads.get(projects_dir).is_some_and(|current| Arc::ptr_eq(current, &read)) {
                caches.index_reads.remove(projects_dir);
                if !caches.project_indexes.get(projects_dir).is_some_and(|kept| Arc::ptr_eq(kept, &index)) {
                    let key = projects_dir.to_owned();
                    remember_bounded(&mut caches.project_indexes, key, index.clone(), MAX_INDEXED_ROOTS);
                }
            }
        }
        index
    }

    fn build_project_index(&self, projects_dir: &str, scan: &FileScan, cache_scope: &str) -> Arc<ProjectIndex> {
        let files = self.indexed_files(projects_dir, FileKind::Transcript, &mut 0, scan, cache_scope);
        let cached = lock(&self.caches).project_indexes.get(projects_dir).cloned();
        if let Some(cached) = cached.filter(|cached| Arc::ptr_eq(&cached.source_files, &files)) {
            self.count_index_hit();
            return cached;
        }
        Arc::new(ProjectIndex::new(files, projects_dir))
    }

    /// The transcript of a session. The app writes only to the newest copy. The index does not refresh stats, so each copy gets a current one.
    pub fn current_root(
        &self,
        index: &ProjectIndex,
        session_id: &str,
        scan: &FileScan,
        cache_scope: &str,
    ) -> Option<Arc<IndexedFile>> {
        let Some(copies) = index.root_copies.get(session_id) else { return index.files.get(session_id).cloned() };
        let mut current: Vec<IndexedFile> = copies
            .iter()
            .filter_map(|copy| {
                let stat = self.stat(&copy.file_path, scan, cache_scope).ok()?;
                Some(IndexedFile { file_path: copy.file_path.clone(), stat })
            })
            .collect();
        current.sort_by(|a, b| {
            b.stat
                .mtime_ms
                .total_cmp(&a.stat.mtime_ms)
                .then_with(|| b.stat.size.total_cmp(&a.stat.size))
                .then_with(|| js::utf16_compare(&a.file_path, &b.file_path))
        });
        current.into_iter().next().map(Arc::new)
    }

    /// Drops what a change of a file or folder makes old, or everything when the file is not known.
    pub fn invalidate(&self, change: Option<&FileChange>) {
        let (file_path, index) = change.map_or(("", false), |change| (change.file_path.as_str(), change.index));
        let mut caches = lock(&self.caches);
        caches.change_generation += 1;
        if file_path.is_empty() || index {
            caches.index_generation += 1;
        }
        if file_path.is_empty() {
            caches.stats.clear();
            caches.sessions.clear();
            caches.file_indexes.clear();
            caches.project_indexes.clear();
            caches.index_reads.clear();
            return;
        }
        let stats: Vec<String> = caches.stats.keys().filter(|key| is_inside(key, file_path)).cloned().collect();
        for key in stats {
            caches.stats.delete(&key);
        }
        caches.sessions.delete(file_path);
        if index {
            caches.index_reads.retain(|root, _| !is_inside(file_path, root));
        }
        let old_roots: Vec<String> = caches
            .file_indexes
            .iter()
            .filter(|(root, cached)| {
                is_inside(file_path, root) && (index || !cached.files.iter().any(|file| file.file_path == file_path))
            })
            .map(|(root, _)| root.clone())
            .collect();
        for root in old_roots {
            caches.index_generation += 1;
            caches.file_indexes.shift_remove(&root);
            caches.index_reads.remove(&root);
        }
    }

    /// Keeps only the caches of these scopes and the lists of these folders.
    pub fn retain(&self, scopes: &[String], roots: HashSet<String>) {
        let mut caches = lock(&self.caches);
        caches.sessions.retain_scopes(scopes.iter().cloned());
        caches.stats.retain_scopes(scopes.iter().cloned());
        let previous = std::mem::take(&mut caches.source_roots);
        for root in previous.difference(&roots) {
            caches.index_generation += 1;
            caches.file_indexes.shift_remove(root);
            caches.project_indexes.shift_remove(root);
            caches.index_reads.remove(root);
        }
        caches.source_roots = roots;
    }
}

fn sort_newest_first(files: &mut [Arc<IndexedFile>]) {
    files.sort_by(|a, b| b.stat.mtime_ms.total_cmp(&a.stat.mtime_ms));
}

struct Walk<'a> {
    reader: &'a ClaudeFiles,
    kind: FileKind,
    scan: &'a FileScan,
    cache_scope: &'a str,
    files: Vec<Arc<IndexedFile>>,
    directories: Vec<(String, StatSignature)>,
    errors: usize,
}

impl Walk<'_> {
    /// Folder by folder, a deeper folder later, as the parallel reads of the baseline end: the last file of a session wins in `ProjectIndex`.
    /// A link below the root is not followed. A file that disappears during the walk is left out.
    fn run(&mut self, root: &str) {
        let mut folders = VecDeque::from([root.to_owned()]);
        while let Some(folder) = folders.pop_front() {
            folders.extend(self.folder(&folder));
        }
    }

    /// Lists the files of a folder and gives its subfolders.
    fn folder(&mut self, folder: &str) -> Vec<String> {
        let mut subfolders = Vec::new();
        let read = path_signature(folder).and_then(|signature| Ok((signature, read_dir_entries(folder)?)));
        let Ok((signature, entries)) = read else {
            self.errors += 1;
            return subfolders;
        };
        self.directories.push((folder.to_owned(), signature));
        for entry in entries {
            let file_path = path::join(&[folder, &entry.name]);
            if entry.file_type.is_dir() {
                subfolders.push(file_path);
            } else if entry.file_type.is_file() && self.kind.has(folder, &entry.name) {
                match self.reader.stat(&file_path, self.scan, self.cache_scope) {
                    Ok(stat) => self.files.push(Arc::new(IndexedFile { file_path, stat })),
                    Err(_) => self.errors += 1,
                }
            }
        }
        subfolders
    }
}

/// `path.basename(file, '.jsonl')`
pub(super) fn transcript_name(file_path: &str) -> &str {
    let name = path::basename(file_path);
    name.strip_suffix(".jsonl").filter(|stem| !stem.is_empty()).unwrap_or(name)
}

/// The folder `levels` above a file.
fn folder_above(file_path: &str, levels: usize) -> &str {
    (0..levels).fold(file_path, |folder, _| path::dirname(folder))
}

/// The session folder of a file that is directly in its `subagents` folder.
fn subagent_session_folder(file_path: &str) -> Option<&str> {
    let parent = path::dirname(file_path);
    let session = path::dirname(parent);
    (path::basename(parent) == "subagents" && !path::basename(session).is_empty()).then_some(session)
}

/// The run folder of a file that is directly in `workflows/<run ID>`.
fn is_in_workflow_run(file_path: &str) -> bool {
    path::basename(folder_above(file_path, 2)) == "workflows"
}

impl ProjectIndex {
    fn new(source_files: FileList, projects_dir: &str) -> Self {
        let mut index = Self::default();
        for file in source_files.iter() {
            let file_path = file.file_path.as_str();
            let name = transcript_name(file_path);
            // The logs of two workflow runs can have the same file name (`journal.jsonl`), so their key is the path.
            let is_log = subagent_session_folder(file_path).is_some() || is_in_workflow_run(file_path);
            let is_root = |file_path: &str| folder_above(file_path, 2) == projects_dir;
            let key = if is_log { file_path } else { name };
            // A copy in a deeper folder (a backup) does not hide the transcript itself.
            if is_root(file_path) || !index.files.get(key).is_some_and(|kept| is_root(&kept.file_path)) {
                index.files.insert(key.to_owned(), file.clone());
            }
            if is_root(file_path) {
                index.root_copies.entry(name.to_owned()).or_default().push(file.clone());
            }
        }
        index.root_copies.retain(|_, copies| copies.len() > 1);
        for file in index.files.values() {
            let file_path = file.file_path.as_str();
            let run = folder_above(file_path, 1);
            // The session folder of `<session>/subagents/workflows/<run ID>/<file>`.
            let run_session =
                subagent_session_folder(folder_above(file_path, 2)).filter(|_| is_in_workflow_run(file_path));
            let key = if let Some(session) = run_session {
                format!("{}\nworkflows/{}", path::dirname(session), path::basename(run))
            } else if let Some(session) = subagent_session_folder(file_path) {
                let name = transcript_name(file_path);
                format!("{}\n{}", path::dirname(session), name.strip_prefix("agent-").unwrap_or(name))
            } else {
                continue;
            };
            index.agent_logs.entry(key).or_default().push(file.clone());
        }
        for file in index.files.values() {
            if let Some(session) = subagent_session_folder(&file.file_path) {
                index.subagents_by_session.entry(format!("{session}.jsonl")).or_default().push(file.clone());
            }
        }
        index.source_files = source_files;
        index
    }
}
