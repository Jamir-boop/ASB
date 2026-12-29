//! Claude Code's live session registry, `<config>/sessions/<pid>.json` (port of `src/claude-registry.mjs`). It is no published API; the
//! waiting status and the `waitingFor` field were observed in Claude Code 2.1.299, so callers treat them as best effort.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind, Read};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;

use super::{lock, pattern};
use crate::data_cache::{StatSignature, path_signature, stat_signature};
use crate::folder::read_dir_sorted;
use crate::js::{self, Lossless, NoPrimitive, Units};
use crate::path;
use crate::platform::Platform;
use crate::platform_paths::strip_windows_verbatim_path;
use crate::process::{pid_alive, process_start};
use crate::reader::{FileScan, STAGES, Stage};
use crate::runtime_text::uninterrupted;
use crate::safe_file::open_record;

const PIPE_FOLDER: &str = r"\\.\pipe\";
const RECORD_SETTLE_MS: f64 = 2_000.0;
const MAX_RECORD_BYTES: u64 = 256 * 1024;
/// Enough current live folders for the board and its supported message routes. Older entries go at the next distinct root.
const MAX_LIVE_FOLDERS: usize = 256;

static RECORD_NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"^([1-9][0-9]*)\.json$"));
static BRIDGE_SESSION: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:cse|session)_[A-Za-z0-9_-]{1,128}$"));

/// `PHONE_NAME`, `^(?:Phone|user)(-[0-9]+)?$`: ASB reserves the owner names for phone and board messages, including old transcripts.
pub fn is_phone_name(name: &str) -> bool {
    name.strip_prefix("Phone").or_else(|| name.strip_prefix("user")).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .strip_prefix('-')
                .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

pub(super) fn is_bridge_session(text: &str) -> bool {
    BRIDGE_SESSION.is_match(text)
}

/// Claude's rule for a Windows messaging address, `^\\\\\.\\pipe\\(?:LOCAL\\)?cc-msg-[0-9a-f]{32}$` in any case (`PEER_PIPE` in
/// `bridge/src/platform.ts`): the name of the pipe in lower case.
fn peer_pipe_name(address: &str) -> Option<String> {
    let address = address.to_ascii_lowercase();
    let name = address.strip_prefix(PIPE_FOLDER)?;
    let id = name.strip_prefix(r"local\").unwrap_or(name).strip_prefix("cc-msg-")?;
    (id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| name.to_owned())
}

/// A verified live record: an owned file whose process is alive with the recorded start time.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveRecord {
    pub pid: u32,
    pub proc_start: String,
    pub session_id: String,
    pub host_session_id: Option<String>,
    /// Free text that Claude Code can cut inside an emoji. A test for `\p{C}` needs the lone surrogate (C-12), so convert only after it.
    pub name: Units,
    pub status: Option<String>,
    pub waiting_for: Option<String>,
    pub status_updated_at: f64,
    pub cwd: Option<String>,
    pub kind: Option<String>,
    pub entrypoint: Option<String>,
    pub started_at: f64,
    pub bridge_session_id: Option<String>,
    /// Only a record of the peer protocol has an inbox that the ASB Bridge can write to.
    pub messaging_socket_path: Option<String>,
}

/// What the registry asks the system. Tests give their own.
#[derive(Clone, Copy)]
pub struct RegistryIo<'a> {
    pub is_alive: &'a dyn Fn(u32) -> bool,
    pub process_start: &'a dyn Fn(u32) -> Option<String>,
    pub now_ms: &'a dyn Fn() -> f64,
    pub list_pipes: &'a dyn Fn() -> io::Result<Vec<String>>,
}

impl RegistryIo<'_> {
    pub fn system() -> Self {
        Self {
            is_alive: &pid_alive,
            process_start: &process_start,
            now_ms: &|| js::now_ms() as f64,
            list_pipes: &|| read_dir_sorted(PIPE_FOLDER),
        }
    }
}

/// The names of the Windows pipes in lower case; `None` when the list cannot be read, so the PID rule applies.
struct Pipes(Option<HashSet<String>>);

impl Pipes {
    fn read(io: &RegistryIo) -> Self {
        Self((io.list_pipes)().ok().map(|names| names.iter().map(|name| name.to_lowercase()).collect()))
    }

    fn lists(&self, address: Option<&str>) -> bool {
        let (Some(names), Some(name)) = (&self.0, address.and_then(peer_pipe_name)) else { return true };
        names.contains(&name)
    }
}

/// The last parsed record of a registry file, with the `lstat` of the file before its read.
#[derive(Clone)]
struct ParsedRecord {
    signature: StatSignature,
    record: Arc<RegistryRecord>,
    settled: bool,
}

struct RegistryRecord {
    value: Value,
    /// The `name` with its lone surrogates; `None` when it is no text.
    name: Option<Units>,
}

/// A registry folder and whether its records have the Windows rules.
pub type RegistryFolder = (String, bool);
pub type LiveRecords = Arc<Vec<LiveRecord>>;

/// The registry reads of one scan (`registryReads`): the loaders of all Claude sources read each real folder once. Take it with
/// `scan.shared::<RegistryReads>()`.
#[derive(Default)]
pub struct RegistryReads {
    reads: Mutex<HashMap<RegistryFolder, FolderRead>>,
    /// By stage, with what gave the records. The last one counts: a read after every kept load, and then the last source.
    live: [Mutex<IndexMap<RegistryFolder, (NoteOrder, LiveRecords)>>; STAGES],
}

/// An error that two loaders get (`io::Error` has no `Clone`).
type SharedError = (ErrorKind, String);
/// The records come from a read, and the place of the source.
type NoteOrder = (bool, usize);
type FolderRead = Arc<OnceLock<Result<LiveRecords, SharedError>>>;

impl RegistryReads {
    /// The records that this scan uses. Between two scans, the engine checks their processes with `live_processes_changed`.
    pub fn live_records(&self) -> IndexMap<RegistryFolder, LiveRecords> {
        self.live_records_until(Stage::AfterRead)
    }

    /// The records of the scan until this stage.
    pub(super) fn live_records_until(&self, last_stage: Stage) -> IndexMap<RegistryFolder, LiveRecords> {
        let mut found = IndexMap::new();
        for stage in &self.live[..=last_stage as usize] {
            found.extend(lock(stage).iter().map(|(folder, (_, records))| (folder.clone(), records.clone())));
        }
        found
    }

    /// The records of a kept load.
    pub(super) fn note_live_records(&self, records: &IndexMap<RegistryFolder, LiveRecords>, scan: &FileScan) {
        for (folder, records) in records {
            self.note(folder.clone(), records.clone(), false, scan);
        }
    }

    fn note(&self, folder: RegistryFolder, records: LiveRecords, is_read: bool, scan: &FileScan) {
        let order = (is_read, scan.source());
        let mut live = lock(&self.live[scan.stage() as usize]);
        if live.get(&folder).is_none_or(|(last, _)| *last <= order) {
            live.insert(folder, (order, records));
        }
    }
}

/// The reader of the live registry with its caches. One engine has one.
#[derive(Default)]
pub struct ClaudeRegistry {
    /// By folder and rules, then by file name. A settled file with the same `lstat` is not opened again; the process check of its record
    /// runs at each read, because a process can end with no file change.
    parsed: Mutex<HashMap<RegistryFolder, Arc<HashMap<String, ParsedRecord>>>>,
    folders: Mutex<IndexMap<RegistryFolder, (RegistryFolder, LiveRecords)>>,
}

impl ClaudeRegistry {
    /// The live records of one folder, read once for each scan. While the watchers see no change in the folder, the last list is used again
    /// with no process check: the source check of the engine does that check.
    pub fn read_folder(&self, root: &str, windows: bool, scan: &FileScan) -> io::Result<LiveRecords> {
        let cached_key = (root.to_owned(), windows);
        let cached = lock(&self.folders).get(&cached_key).cloned();
        let reads = scan.shared::<RegistryReads>();
        let (key, records) = match cached {
            Some(cached) if scan.unchanged(root) => cached,
            _ => {
                let read = self.read_shared_folder(root, windows, &reads);
                let mut folders = lock(&self.folders);
                match read {
                    Err(error) => {
                        folders.shift_remove(&cached_key);
                        return Err(error);
                    }
                    Ok(read) => {
                        if folders.len() >= MAX_LIVE_FOLDERS {
                            folders.shift_remove_index(0);
                        }
                        folders.insert(cached_key, read.clone());
                        read
                    }
                }
            }
        };
        reads.note(key, records.clone(), true, scan);
        Ok(records)
    }

    fn read_shared_folder(
        &self,
        root: &str,
        windows: bool,
        reads: &RegistryReads,
    ) -> io::Result<(RegistryFolder, LiveRecords)> {
        let key = (real_path(root)?, windows);
        let read = lock(&reads.reads).entry(key.clone()).or_default().clone();
        let records = read.get_or_init(|| {
            self.read_live(&[&key.0], windows, &RegistryIo::system())
                .map(Arc::new)
                .map_err(|error| (error.kind(), error.to_string()))
        });
        match records {
            Ok(records) => Ok((key, records.clone())),
            Err((kind, text)) => Err(io::Error::new(*kind, text.clone())),
        }
    }

    /// The verified live records of these folders. The Windows rules run only for a caller that asks for them: the PID, and for a record with
    /// a message pipe, that the pipe exists. The pipe of a dead process goes with it, so a reused PID cannot keep its record. ASB Bridge
    /// proves the start time, the pipe server, and the user at the write.
    pub fn read_live(&self, roots: &[&str], windows: bool, io: &RegistryIo) -> io::Result<Vec<LiveRecord>> {
        if !windows && Platform::CURRENT != Platform::Linux {
            return Ok(Vec::new());
        }
        let pipes = if windows { Pipes::read(io) } else { Pipes(None) };
        let mut real_roots: Vec<String> = Vec::new();
        for root in roots.iter().filter_map(|root| real_path(root).ok()) {
            if !real_roots.contains(&root) {
                real_roots.push(root);
            }
        }
        let mut records = IndexMap::new();
        for root in real_roots {
            let key = (root, windows);
            let files = match read_dir_sorted(&key.0) {
                Ok(files) => files,
                Err(error) => {
                    lock(&self.parsed).remove(&key);
                    if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) {
                        continue;
                    }
                    return Err(error);
                }
            };
            let parsed = self.parse_files(key, &files, io);
            for file in &files {
                let (Some(parsed), Some(pid)) = (parsed.get(file), file_pid(file)) else { continue };
                let live = live_record(&parsed.record, pid, windows, io, &pipes).map_err(io::Error::other)?;
                if let Some(live) = live {
                    records.insert((live.pid, live.proc_start.clone()), live);
                }
            }
        }
        Ok(records.into_values().collect())
    }

    /// The parsed records of the files of one folder, from the last read where a file did not change.
    fn parse_files(
        &self,
        key: RegistryFolder,
        files: &[String],
        io: &RegistryIo,
    ) -> Arc<HashMap<String, ParsedRecord>> {
        let platform = if key.1 { Platform::Windows } else { Platform::Linux };
        let previous = lock(&self.parsed).get(&key).cloned().unwrap_or_default();
        let parsed = files.iter().filter(|file| RECORD_NAME.is_match(file)).filter_map(|file| {
            let file_path = path::join(&[&key.0, file]);
            let read_at_ms = (io.now_ms)();
            let info = uninterrupted(|| fs::symlink_metadata(&file_path)).ok()?;
            let signature = link_signature(&file_path, &info);
            let cached = previous.get(file);
            if let Some(cached) = cached.filter(|cached| cached.settled && cached.signature == signature) {
                return Some((file.clone(), cached.clone()));
            }
            // File times are coarse, so a second write of the same size soon after the first can keep the stat: a file changed in the last
            // 2 s is read again. A failed read (for example, no free file handle or a half-written file) is also tried again at the next
            // read, and until then the last record that parsed from the file stands in, so a live process does not seem to end.
            let record = read_record(&file_path, platform, &info);
            let parsed = match (record, cached) {
                (Some(record), _) => ParsedRecord {
                    signature,
                    record: Arc::new(record),
                    settled: signature.mtime_ms.max(signature.ctime_ms) < read_at_ms - RECORD_SETTLE_MS,
                },
                (None, Some(cached)) => ParsedRecord { settled: false, ..cached.clone() },
                (None, None) => return None,
            };
            Some((file.clone(), parsed))
        });
        let parsed: Arc<HashMap<_, _>> = Arc::new(parsed.collect());
        lock(&self.parsed).insert(key, parsed.clone());
        parsed
    }
}

/// `readRecord`
fn read_record(file_path: &str, platform: Platform, link_info: &Metadata) -> Option<RegistryRecord> {
    let (handle, size) = open_record(file_path, platform, MAX_RECORD_BYTES, Some(link_info))?;
    read_sized(handle, size)
}

/// A file that has more than `size` bytes now grew after its `stat` and is refused.
fn read_sized(handle: File, size: u64) -> Option<RegistryRecord> {
    let mut bytes = Vec::with_capacity(size as usize + 1);
    handle.take(size + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > size {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let value = js::parse(&text).ok().filter(js::truthy)?;
    let name = value.get("name").and_then(Value::as_str).map(|name| exact_name(&text, name));
    Some(RegistryRecord { value, name })
}

/// Only a name with U+FFFD can have had a lone surrogate, so only its record is parsed again.
fn exact_name(record: &str, name: &str) -> Units {
    let exact = name.contains(char::REPLACEMENT_CHARACTER).then(|| js::parse_lossless(record).ok()).flatten();
    match exact.as_ref().and_then(|record| record.get("name")) {
        Some(Lossless::String(name)) => name.clone(),
        _ => name.into(),
    }
}

fn real_path(folder: &str) -> io::Result<String> {
    let real = fs::canonicalize(folder)?.to_string_lossy().into_owned();
    Ok(if cfg!(windows) { strip_windows_verbatim_path(&real) } else { real })
}

/// `lstat` with the file ID and the change time also on Windows, where only an open file has them. A link gives no record there.
fn link_signature(file_path: &str, info: &Metadata) -> StatSignature {
    let opened = if cfg!(windows) && !info.is_symlink() { path_signature(file_path).ok() } else { None };
    opened.unwrap_or_else(|| stat_signature(info))
}

/// The number in the name of a registry file. A larger number than a system can give has no process.
fn file_pid(file: &str) -> Option<u32> {
    RECORD_NAME.captures(file)?[1].parse().ok()
}

fn live_record(
    record: &RegistryRecord,
    pid: u32,
    windows: bool,
    io: &RegistryIo,
    pipes: &Pipes,
) -> Result<Option<LiveRecord>, NoPrimitive> {
    let (record, name) = (&record.value, &record.name);
    let text = |key: &str| record.get(key).and_then(Value::as_str);
    let own_text = |key: &str| text(key).map(str::to_owned);
    let time = |key: &str| record.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let (Some(name), Some(session_id)) = (name, text("sessionId")) else { return Ok(None) };
    let Some(proc_start) = record.get("procStart").filter(|start| !start.is_null()) else { return Ok(None) };
    if record.get("pid").and_then(Value::as_f64) != Some(f64::from(pid)) {
        return Ok(None);
    }
    let address = text("messagingSocketPath");
    let start = if windows {
        proc_start
            .as_str()
            .filter(|start| is_file_time(start))
            .map(str::to_owned)
            .filter(|_| (io.is_alive)(pid) && pipes.lists(address))
    } else {
        match (io.process_start)(pid) {
            Some(start) if start == js::try_string_of(proc_start)? => Some(start),
            _ => None,
        }
    };
    let Some(proc_start) = start else { return Ok(None) };
    let has_inbox = record.get("peerProtocol").and_then(Value::as_f64) == Some(1.0);
    Ok(Some(LiveRecord {
        pid,
        proc_start,
        session_id: session_id.to_owned(),
        host_session_id: own_text("hostSessionId"),
        name: name.clone(),
        status: own_text("status"),
        waiting_for: own_text("waitingFor").filter(|text| js::utf16_len(text) <= 64),
        status_updated_at: time("statusUpdatedAt"),
        cwd: own_text("cwd"),
        kind: own_text("kind"),
        entrypoint: own_text("entrypoint"),
        started_at: time("startedAt"),
        bridge_session_id: own_text("bridgeSessionId").filter(|id| is_bridge_session(id)),
        messaging_socket_path: address
            .filter(|address| has_inbox && (!windows || peer_pipe_name(address).is_some()))
            .map(str::to_owned),
    }))
}

/// `^[0-9]{1,20}$`
fn is_file_time(text: &str) -> bool {
    (1..=20).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// The same PID and pipe rules as the registry reader, without reading its files.
pub fn live_processes_changed(records: &[LiveRecord], windows: bool, io: &RegistryIo) -> bool {
    if !windows {
        return records.iter().any(|record| (io.process_start)(record.pid).as_ref() != Some(&record.proc_start));
    }
    let pipes = Pipes::read(io);
    records.iter().any(|record| !(io.is_alive)(record.pid) || !pipes.lists(record.messaging_socket_path.as_deref()))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// a registry record that grows after its stat is refused
    #[test]
    fn a_registry_record_that_grows_after_its_stat_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("101.json");
        fs::write(&file, r#"{"pid":101,"sessionId":"session","name":"synthetic","procStart":"1"}"#).unwrap();
        let open = || open_record(&file, Platform::Windows, MAX_RECORD_BYTES, None).unwrap();
        let (handle, size) = open();
        assert_eq!(read_sized(handle, size).unwrap().value["pid"], 101);
        let (handle, size) = open();
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b" ").unwrap();
        assert!(read_sized(handle, size).is_none());
    }

    #[test]
    fn a_registry_record_has_at_most_256_kib() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("101.json").to_str().unwrap().to_owned();
        for (spaces, is_read) in [(256 * 1024 - 11, true), (256 * 1024 - 10, false)] {
            fs::write(&file, format!("{{\"pid\":101}}{}", " ".repeat(spaces))).unwrap();
            let info = fs::symlink_metadata(&file).unwrap();
            assert_eq!(read_record(&file, Platform::CURRENT, &info).is_some(), is_read, "{spaces}");
        }
    }
}
