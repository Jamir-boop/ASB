//! The sessions of claude.ai from the HTTP cache of the Claude app (port of `src/claude-remote-data.mjs`).

mod body;
mod positions;
mod sources;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use indexmap::IndexMap;
use regex::Regex;

pub use body::{
    BodyKind, BodyOptions, RemoteResponse, RemoteSession, claude_remote_deep_link, parse_claude_remote_body,
};
pub use sources::ClaudeSources;

use super::rows::CLAUDE_DESKTOP_CODE;
use super::{is_inside, lock, pattern};
use crate::concurrency::map_with_concurrency;
use crate::data_cache::{StatSignature, file_signature, path_signature};
use crate::folder::read_dir_sorted;
use crate::js;
use crate::node_url::NodeUrl;
use crate::path;
use crate::platform::Platform;
use crate::positions_api::PositionSource;
use crate::reader::{FileChange, FileScan, LoadError};
use crate::runtime_text::uninterrupted;
use crate::thread::{Thread, ThreadStatus, Threads};
use body::{MAX_BODY_BYTES, MAX_SESSIONS};

const INITIAL_MAGIC: u64 = 0xfcfb_6d1b_a772_5c30;
const FINAL_MAGIC: u64 = 0xf4fa_6f45_970d_41d8;
/// The bytes before the key, and the ones of a footer.
const HEADER_BYTES: u64 = 24;
const MAX_KEY_BYTES: u32 = 2048;
const MAX_INDEX_ENTRIES: usize = 50_000;
const MAX_RESPONSES: usize = 512;
const MAX_CACHES: usize = 32;
const FILE_CONCURRENCY: usize = 6;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const ACTIVITY_WINDOW_MS: f64 = 6.0 * 60.0 * 60.0 * 1000.0;
/// Cursor times are server times; a PC clock that runs a little behind must not hide the cloud rows.
const CLOCK_SKEW_MS: f64 = 5.0 * 60_000.0;

static ENTRY_NAME: LazyLock<Regex> = LazyLock::new(|| pattern("^[a-f0-9]{16}_0$"));

/// The cache entry of a session list or watch.
#[derive(Clone, Debug, PartialEq)]
struct SourceKey {
    kind: BodyKind,
    start_cursor: String,
    body_start: u64,
}

/// What the header of an entry says.
enum EntryKey {
    Source(SourceKey),
    /// The app did not write all of the header.
    Partial,
    /// An entry of another URL.
    Other,
    BadHeader,
}

/// What the reader knows about an entry. The signature is the one of the last read, or `None` to read it again.
#[derive(Clone)]
enum KnownKey {
    Source(SourceKey, Option<StatSignature>),
    Partial(Option<StatSignature>),
    NoSource,
}

impl KnownKey {
    fn forget_signature(&mut self) {
        if let Self::Source(_, signature) | Self::Partial(signature) = self {
            *signature = None;
        }
    }
}

type SharedScan = Arc<OnceLock<Result<(), LoadError>>>;

#[derive(Default)]
struct CacheState {
    directory: Option<StatSignature>,
    keys: IndexMap<String, KnownKey>,
    responses: IndexMap<String, Arc<RemoteResponse>>,
    /// The entries with a bad header, which a new engine reads again.
    headerless: HashSet<String>,
    is_seeded: bool,
    scanned_at_ms: i64,
    /// The scan that runs now. Loads at the same time share it.
    scan: Option<SharedScan>,
}

impl CacheState {
    fn note_key(&mut self, name: &str, key: EntryKey, signature: StatSignature) {
        let known = match key {
            EntryKey::Source(key) => KnownKey::Source(key, None),
            EntryKey::Partial => KnownKey::Partial(Some(signature)),
            EntryKey::Other => KnownKey::NoSource,
            EntryKey::BadHeader => {
                self.headerless.insert(name.to_owned());
                KnownKey::NoSource
            }
        };
        self.keys.insert(name.to_owned(), known);
    }

    /// Cache entries can disappear at any time: the next scan lists the folder again.
    fn drop_entry(&mut self, name: &str) {
        self.responses.shift_remove(name);
        self.keys.shift_remove(name);
        self.directory = None;
    }

    fn bound_responses(&mut self, now_ms: f64) {
        let mut ordered: Vec<(&String, &Arc<RemoteResponse>)> = self.responses.iter().collect();
        ordered.sort_by(|a, b| b.1.mtime_ms.total_cmp(&a.1.mtime_ms));
        let newest = ordered.iter().take(MAX_RESPONSES).map(|(_, response)| *response);
        let chain = current_response_chain(newest, now_ms);
        let mut count = 0;
        let mut dropped = Vec::new();
        for (index, (name, response)) in ordered.iter().enumerate() {
            count += response.records.len();
            // Cursor-linked updates can repeat records from the full list.
            let is_linked = || chain.iter().any(|linked| Arc::ptr_eq(linked, response));
            if index >= MAX_RESPONSES || count > MAX_SESSIONS && !is_linked() {
                dropped.push((*name).clone());
            }
        }
        for name in dropped {
            self.responses.shift_remove(&name);
        }
    }
}

#[derive(Default)]
struct RemoteCache {
    state: Mutex<CacheState>,
}

/// The sessions of one app folder.
#[derive(Clone, Debug, Default)]
pub struct RemoteLoad {
    pub threads: Threads,
    /// The app has no complete list in its cache.
    pub is_partial: bool,
    /// There is a cache that ASB does not read.
    pub is_unread: bool,
}

/// The reader of the claude.ai cache. One engine has one.
#[derive(Default)]
pub struct RemoteReader {
    caches: Mutex<IndexMap<String, Arc<RemoteCache>>>,
    positions: Mutex<Option<Arc<dyn PositionSource>>>,
    /// Two large bodies are never in memory at the same time.
    parser: Mutex<()>,
    generation: AtomicU64,
}

fn parser_error() -> LoadError {
    LoadError::new("The remote cache parser stopped. Retry the source scan.")
}

fn cache_folder(app_dir: &str) -> String {
    path::join(&[app_dir, "Cache", "Cache_Data"])
}

impl RemoteReader {
    /// `loadClaudeRemoteThreads`
    pub fn load(
        &self,
        app_dir: &str,
        platform: Platform,
        scan: &FileScan,
        now_ms: f64,
    ) -> Result<RemoteLoad, LoadError> {
        let root = cache_folder(app_dir);
        // Windows Claude uses the Chromium blockfile cache, not the simple cache that this reader parses (spike S2).
        if platform.is_windows() {
            let is_unread = uninterrupted(|| fs::metadata(&root)).is_ok_and(|info| info.is_dir());
            return Ok(RemoteLoad { is_unread, ..RemoteLoad::default() });
        }
        let cache = {
            let mut caches = lock(&self.caches);
            let cache = caches.entry(root.clone()).or_default().clone();
            if caches.len() > MAX_CACHES {
                caches.shift_remove_index(0);
            }
            cache
        };
        let shared = {
            let mut state = lock(&cache.state);
            if state.scan.is_none() && (state.directory.is_none() || !scan.unchanged(&root)) {
                state.scan = Some(SharedScan::default());
            }
            state.scan.clone()
        };
        if let Some(shared) = shared {
            let result = shared.get_or_init(|| self.scan_or_clear(&root, &cache, now_ms)).clone();
            let mut state = lock(&cache.state);
            if state.scan.as_ref().is_some_and(|scan| Arc::ptr_eq(scan, &shared)) {
                state.scan = None;
            }
            drop(state);
            result?;
        }
        let mut state = lock(&cache.state);
        state.bound_responses(now_ms);
        Ok(remote_threads(state.responses.values(), now_ms))
    }

    /// The close of the engine: a running scan fails, and the next one starts again (`shutdownClaudeRemoteParser`).
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// `invalidateClaudeRemoteData`
    pub fn invalidate(&self, change: Option<&FileChange>) {
        let change = change.filter(|change| !change.file_path.is_empty());
        for (root, cache) in lock(&self.caches).iter() {
            let mut state = lock(&cache.state);
            let Some(change) = change else {
                state.directory = None;
                state.keys.values_mut().for_each(KnownKey::forget_signature);
                continue;
            };
            if !is_inside(&change.file_path, root) {
                continue;
            }
            let key = state.keys.get_mut(path::basename(&change.file_path));
            let is_known = key.is_some();
            if let Some(key) = key {
                key.forget_signature();
            }
            if change.index || !is_known {
                state.directory = None;
            }
        }
    }

    /// If a change in the cache folder can change a row (`isClaudeRemoteCacheEvent`). `is_rename` is the event `rename`.
    pub fn is_cache_event(&self, root: &str, filename: &str, is_rename: bool) -> bool {
        if filename.is_empty() {
            return true;
        }
        let name = path::basename(filename);
        let is_source = || {
            let cache = lock(&self.caches).get(root).cloned();
            cache.is_some_and(|cache| matches!(lock(&cache.state).keys.get(name), Some(KnownKey::Source(..))))
        };
        ENTRY_NAME.is_match(name) && (is_rename || is_source())
    }

    fn scan_or_clear(&self, root: &str, cache: &RemoteCache, now_ms: f64) -> Result<(), LoadError> {
        let result = self.scan(root, cache, now_ms);
        if result.as_ref().is_err_and(LoadError::is_missing) {
            let mut state = lock(&cache.state);
            state.keys.clear();
            state.responses.clear();
            state.directory = None;
            return Ok(());
        }
        result
    }

    /// `scanCache`. No lock is held while a file is read.
    fn scan(&self, root: &str, cache: &RemoteCache, now_ms: f64) -> Result<(), LoadError> {
        let generation = self.generation.load(Ordering::Relaxed);
        let is_stopped = || generation != self.generation.load(Ordering::Relaxed);
        let check = || {
            if is_stopped() {
                lock(&cache.state).directory = None;
                return Err(parser_error());
            }
            Ok(())
        };
        let directory = path_signature(root)?;
        if lock(&cache.state).directory != Some(directory) {
            self.find_entries(root, cache, &is_stopped)?;
            check()?;
            let mut state = lock(&cache.state);
            state.directory = Some(directory);
            state.scanned_at_ms = js::now_ms().div_euclid(DAY_MS) * DAY_MS;
        }
        let files = self.changed_entries(root, cache, &is_stopped);
        check()?;
        for (name, key, signature) in files {
            if is_stopped() {
                break;
            }
            let known = lock(&cache.state).keys.get(&name).cloned();
            if matches!(known, Some(KnownKey::Source(_, read)) if read == Some(signature)) {
                continue;
            }
            let read = self.read_response(&path::join(&[root, &name]), &key);
            let mut state = lock(&cache.state);
            match read {
                Ok(_) | Err(_) if is_stopped() => state.drop_entry(&name),
                Ok(ResponseRead::Changed) => {}
                Ok(ResponseRead::Response(response)) => {
                    match response {
                        Some(response) => {
                            state.responses.insert(name.clone(), response.into());
                            state.bound_responses(now_ms);
                        }
                        None => drop(state.responses.shift_remove(&name)),
                    }
                    if let Some(KnownKey::Source(_, read)) = state.keys.get_mut(&name) {
                        *read = Some(signature);
                    }
                }
                Err(_) => state.drop_entry(&name),
            }
        }
        check()?;
        lock(&cache.state).bound_responses(now_ms);
        Ok(())
    }

    /// Lists the folder and reads the key of each new entry.
    fn find_entries(&self, root: &str, cache: &RemoteCache, is_stopped: &(dyn Fn() -> bool + Sync)) -> io::Result<()> {
        let mut names = read_dir_sorted(root)?;
        names.retain(|name| ENTRY_NAME.is_match(name));
        let is_new = {
            let present: HashSet<&str> = names.iter().map(String::as_str).collect();
            let mut state = lock(&cache.state);
            let CacheState { keys, responses, .. } = &mut *state;
            keys.retain(|name, _| present.contains(name.as_str()));
            responses.retain(|name, _| keys.contains_key(name));
            state.keys.is_empty()
        };
        let positions = lock(&self.positions).clone();
        if let Some(positions) = positions
            && !std::mem::replace(&mut lock(&cache.state).is_seeded, true)
            && is_new
        {
            let known = positions::known_entries(root, &names, &*positions);
            lock(&cache.state).keys.extend(known.into_iter().map(|name| (name, KnownKey::NoSource)));
        }
        let unknown: Vec<&String> = {
            let state = lock(&cache.state);
            let room = MAX_INDEX_ENTRIES.saturating_sub(state.keys.len());
            names.iter().filter(|name| !state.keys.contains_key(*name)).take(room).collect()
        };
        let read = map_with_concurrency(&unknown, FILE_CONCURRENCY, |name, _| {
            if is_stopped() {
                return None;
            }
            let mut file = File::open(path::join(&[root, name])).ok()?;
            let signature = file_signature(&file).ok()?;
            Some((read_key(&mut file).ok()?, signature))
        });
        let mut state = lock(&cache.state);
        for (name, read) in unknown.into_iter().zip(read) {
            if let Some((key, signature)) = read {
                state.note_key(name, key, signature);
            }
        }
        Ok(())
    }

    /// The newest entries of a list or watch, with their current signatures. A key that was not complete is read again.
    fn changed_entries(
        &self,
        root: &str,
        cache: &RemoteCache,
        is_stopped: &(dyn Fn() -> bool + Sync),
    ) -> Vec<(String, SourceKey, StatSignature)> {
        let candidates: Vec<(String, KnownKey)> = {
            let state = lock(&cache.state);
            let known = state.keys.iter().filter(|(_, key)| !matches!(key, KnownKey::NoSource));
            known.map(|(name, key)| (name.clone(), key.clone())).collect()
        };
        let read = map_with_concurrency(&candidates, FILE_CONCURRENCY, |(name, known), _| {
            if is_stopped() {
                return None;
            }
            let file_path = path::join(&[root, name]);
            let result = path_signature(&file_path).and_then(|signature| {
                let key = match known {
                    KnownKey::Partial(read) if *read != Some(signature) => Some(read_key(&mut File::open(file_path)?)?),
                    _ => None,
                };
                Ok((signature, key))
            });
            Some(result)
        });
        let mut files = Vec::new();
        let mut state = lock(&cache.state);
        for ((name, known), read) in candidates.into_iter().zip(read) {
            let source = match (read, known) {
                (None, _) => continue,
                (Some(Err(_)), _) => {
                    state.drop_entry(&name);
                    continue;
                }
                (Some(Ok((signature, None))), KnownKey::Source(key, _)) => Some((key, signature)),
                (Some(Ok((_, None))), _) => None,
                (Some(Ok((signature, Some(key)))), _) => {
                    let source = if let EntryKey::Source(key) = &key { Some((key.clone(), signature)) } else { None };
                    state.note_key(&name, key, signature);
                    source
                }
            };
            files.extend(source.map(|(key, signature)| (name, key, signature)));
        }
        drop(state);
        files.sort_by(|a, b| b.2.mtime_ms.total_cmp(&a.2.mtime_ms));
        files.truncate(MAX_RESPONSES);
        files
    }

    fn read_response(&self, file_path: &str, key: &SourceKey) -> io::Result<ResponseRead> {
        let _one_at_a_time = lock(&self.parser);
        read_response_body(file_path, key)
    }
}

/// Exactly `length` bytes from `position`, or `None` when the file has fewer. An interrupted read is an error.
fn read_bytes(file: &mut File, length: u64, position: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = vec![0; length as usize];
    file.seek(SeekFrom::Start(position))?;
    let count = file.read(&mut bytes)?;
    Ok((count as u64 == length).then_some(bytes))
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    bytes[at..at + 4].iter().rev().fold(0, |number, byte| number << 8 | u32::from(*byte))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from(u32_at(bytes, at + 4)) << 32 | u64::from(u32_at(bytes, at))
}

fn read_key(file: &mut File) -> io::Result<EntryKey> {
    let header = read_bytes(file, HEADER_BYTES, 0)?.filter(|header| u64_at(header, 0) == INITIAL_MAGIC);
    let Some(header) = header else { return Ok(EntryKey::Partial) };
    let length = u32_at(&header, 12);
    if u32_at(&header, 8) != 5 || length == 0 || length > MAX_KEY_BYTES {
        return Ok(EntryKey::BadHeader);
    }
    let Some(key) = read_bytes(file, length.into(), HEADER_BYTES)? else { return Ok(EntryKey::Partial) };
    let source = source_key(&String::from_utf8_lossy(&key));
    Ok(source.map_or(EntryKey::Other, |(kind, start_cursor)| {
        EntryKey::Source(SourceKey { kind, start_cursor, body_start: HEADER_BYTES + u64::from(length) })
    }))
}

/// The kind of reply and the cursor in the key of a cache entry.
fn source_key(key: &str) -> Option<(BodyKind, String)> {
    let url = key.strip_prefix("1/0/").filter(|url| url.starts_with("https://claude.ai/"))?;
    let found = NodeUrl::parse(url, None)?;
    let url = &found.url;
    if url.fragment().is_some_and(|fragment| !fragment.is_empty()) {
        return None;
    }
    // Any query parameters: the app adds new ones (keepalive_tolerance_seconds since 2026-10).
    let kind = match &*found.text(url.path()) {
        "/v1/code/sessions" => BodyKind::List,
        "/v1/code/sessions/watch" => BodyKind::Watch,
        _ => return None,
    };
    let start_cursor = url.query_pairs().find(|(name, _)| name == "resume_token");
    Some((kind, start_cursor.map(|(_, value)| value.into_owned()).unwrap_or_default()))
}

enum ResponseRead {
    /// The file changed during the read: keep the last parse and read it again.
    Changed,
    /// `None`: the entry has no valid reply.
    Response(Option<RemoteResponse>),
}

fn read_response_body(file_path: &str, key: &SourceKey) -> io::Result<ResponseRead> {
    const NONE: ResponseRead = ResponseRead::Response(None);
    let mut file = File::open(file_path)?;
    let signature = file_signature(&file)?;
    let size = signature.size as u64;
    if !matches!(read_key(&mut file)?, EntryKey::Source(current) if current == *key)
        || size < key.body_start + HEADER_BYTES
    {
        return Ok(NONE);
    }
    let Some(footer) = read_bytes(&mut file, HEADER_BYTES, size - HEADER_BYTES)? else { return Ok(NONE) };
    let is_complete = u64_at(&footer, 0) == FINAL_MAGIC;
    let body_end = if is_complete {
        let flags = u32_at(&footer, 8);
        if flags & !3 != 0 {
            return Ok(NONE);
        }
        let digest_bytes = if flags & 2 == 0 { 0 } else { 32 };
        let after_body = HEADER_BYTES + digest_bytes + u64::from(u32_at(&footer, 16)) + HEADER_BYTES;
        let Some(body_end) = size.checked_sub(after_body).filter(|end| *end >= key.body_start) else { return Ok(NONE) };
        let body_footer = read_bytes(&mut file, HEADER_BYTES, body_end)?;
        if !body_footer.is_some_and(|footer| u64_at(&footer, 0) == FINAL_MAGIC) {
            return Ok(NONE);
        }
        body_end
    } else {
        // Chromium keeps stream-0 HTTP headers in memory until Close. Open gzip watches have a zero-filled reserved tail.
        if key.kind != BodyKind::Watch || footer.iter().any(|byte| *byte != 0) {
            return Ok(NONE);
        }
        size - HEADER_BYTES
    };
    let length = body_end - key.body_start;
    if length == 0 || length > MAX_BODY_BYTES as u64 {
        return Ok(NONE);
    }
    let Some(mut body) = read_bytes(&mut file, length, key.body_start)? else { return Ok(NONE) };
    if file_signature(&file)? != signature {
        return Ok(ResponseRead::Changed);
    }
    if !is_complete {
        body.truncate(body.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1));
        let has_footer = || body.windows(8).any(|bytes| bytes == FINAL_MAGIC.to_le_bytes());
        if !body.starts_with(&[0x1f, 0x8b]) || has_footer() {
            return Ok(NONE);
        }
    }
    let options = BodyOptions {
        kind: key.kind,
        start_cursor: &key.start_cursor,
        incomplete: !is_complete,
        mtime_ms: signature.mtime_ms,
    };
    Ok(ResponseRead::Response(parse_claude_remote_body(&body, &options)))
}

/// The newest reply and the ones that it goes on from, the oldest first.
fn current_response_chain<'a>(
    responses: impl IntoIterator<Item = &'a Arc<RemoteResponse>>,
    now_ms: f64,
) -> Vec<&'a Arc<RemoteResponse>> {
    let is_valid = |response: &&Arc<RemoteResponse>| {
        response.observed_at_ms > 0.0 && response.observed_at_ms <= now_ms + CLOCK_SKEW_MS
    };
    let mut valid: Vec<&Arc<RemoteResponse>> = responses.into_iter().filter(is_valid).collect();
    valid.sort_by(|a, b| b.observed_at_ms.total_cmp(&a.observed_at_ms).then_with(|| b.mtime_ms.total_cmp(&a.mtime_ms)));
    if valid.is_empty() {
        return valid;
    }
    let mut chain = vec![valid.remove(0)];
    while let Some(first) = chain.last()
        && first.kind == BodyKind::Watch
        && !first.start_cursor.is_empty()
        && let Some(previous) = valid.iter().position(|candidate| {
            candidate.last_cursor == first.start_cursor && candidate.observed_at_ms <= first.observed_at_ms
        })
    {
        chain.push(valid.remove(previous));
    }
    chain.reverse();
    chain
}

/// ponytail: only cached observations; complete remote coverage needs a supported app export or API.
fn remote_threads<'a>(responses: impl IntoIterator<Item = &'a Arc<RemoteResponse>>, now_ms: f64) -> RemoteLoad {
    let chain = current_response_chain(responses, now_ms);
    let (Some(first), Some(last)) = (chain.first(), chain.last()) else { return RemoteLoad::default() };
    let mut sessions: IndexMap<&str, &RemoteSession> = IndexMap::new();
    for (id, session) in chain.iter().flat_map(|response| &response.records) {
        match session {
            Some(session) => drop(sessions.insert(id, session)),
            None => drop(sessions.shift_remove(id.as_str())),
        }
    }
    let threads = sessions.into_iter().take(MAX_SESSIONS);
    let threads = threads.map(|(id, session)| remote_thread(id, session, last.observed_at_ms, now_ms).into()).collect();
    RemoteLoad { threads, is_partial: first.kind != BodyKind::List, is_unread: false }
}

fn remote_thread(id: &str, session: &RemoteSession, observed_at_ms: f64, now_ms: f64) -> Thread {
    let title = if session.title.is_empty() { "Untitled remote session" } else { &session.title };
    let mut thread = Thread {
        id: format!("{CLAUDE_DESKTOP_CODE}:{id}"),
        external_id: id.to_owned(),
        provider: CLAUDE_DESKTOP_CODE.to_owned(),
        provider_label: "Claude Desktop Code".to_owned(),
        source: "claude-remote-cache".to_owned(),
        title: title.to_owned(),
        project_name: session.project_name.clone(),
        archived: session.session_status == "archived",
        created_at_ms: session.created_at_ms,
        updated_at_ms: session.updated_at_ms,
        remote_worker_status: session.worker_status.clone(),
        remote_session_status: session.session_status.clone(),
        remote_connection_status: session.connection_status.clone(),
        remote_environment_kind: session.environment_kind.clone(),
        remote_observed_at_ms: observed_at_ms,
        app_deep_link: claude_remote_deep_link(id),
        ..Thread::default()
    };
    let state = claude_remote_status(&thread, now_ms).state;
    thread.native_unread = session.unread.filter(|_| state != "unknown");
    thread.read_status = match thread.native_unread {
        None => "unknown",
        Some(true) => "unread",
        Some(false) => "read",
    }
    .to_owned();
    if state == "idle" && session.session_status == "failed" {
        "failed".clone_into(&mut thread.latest_lifecycle_kind);
        thread.latest_lifecycle_at_ms = session.event_at_ms;
    } else if state == "idle" && matches!(session.status_bucket.as_str(), "completed" | "review_ready") {
        thread.latest_agent_final_at_ms = session.event_at_ms;
    }
    thread
}

/// The state of a claude.ai session from its cached reply (`claudeRemoteStatus`).
pub fn claude_remote_status(thread: &Thread, now_ms: f64) -> ThreadStatus {
    let observed = thread.remote_observed_at_ms;
    let session = thread.remote_session_status.as_str();
    let environment = thread.remote_environment_kind.as_str();
    let is_known = matches!(environment, "bridge" | "anthropic_cloud")
        && matches!(session, "active" | "archived" | "paused" | "failed");
    let (state, reason) =
        if observed == 0.0 || observed > now_ms + CLOCK_SKEW_MS || now_ms - observed > ACTIVITY_WINDOW_MS {
            ("unknown", "The cached remote observation is missing or too old.")
        } else if !is_known {
            ("unknown", "The cached remote session state is not known.")
        } else if environment == "bridge" && thread.remote_connection_status != "connected" {
            ("unknown", "The cached Remote Control connection is not connected.")
        } else if matches!(session, "paused" | "failed") {
            ("idle", "The remote session stopped.")
        } else {
            match thread.remote_worker_status.as_str() {
                "running" => ("working", "The cached remote worker is running."),
                "requires_action" => ("waiting", "The cached remote worker requires a user action."),
                "idle" => ("idle", "The cached remote worker is idle."),
                _ => ("unknown", "The cached remote worker state is not known."),
            }
        };
    ThreadStatus { state, reason: reason.to_owned() }
}
