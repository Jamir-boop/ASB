//! The Pi sessions: rows from the session files and the live records of the ASB Pi extension, and the focus of a live session
//! (`src/pi-data.mjs`).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;

use crate::concurrency::map_with_concurrency;
use crate::data_cache::mtime_ms;
use crate::focus::{
    KittyFocus, KittyRecord, KittyTarget, MAX_LISTEN_ON, focus_kitty_target, is_digits, is_kitty_listen_on,
    kitty_ancestor, kitty_focus_target,
};
use crate::folder::{FolderEntry, read_dir_entries, read_dir_sorted};
use crate::js::{self, NoPrimitive};
use crate::opener::OpenError;
use crate::path;
use crate::platform::{Env, Platform, env_text};
use crate::platform_paths::{expand_home, find_executable, records_dir};
use crate::process::{error_code, pid_alive, process_start, run_command, windows_process_start};
use crate::reader::{
    FileChange, FileScan, LoadError, Loaded, ProviderState, ProviderStatus, ReaderSource, SourceReader,
};
use crate::references::{is_token, is_uuid};
use crate::runtime_text::uninterrupted;
use crate::safe_file::read_record;
use crate::text::{claude_title, project_name_from_cwd};
use crate::thread::{Thread, ThreadStatus, Threads};

pub const PI_FOCUS_ERROR: &str = "ASB could not focus this Pi session in kitty.";
pub const PI_WT_FOCUS_ERROR: &str = "ASB could not focus this Pi session in Windows Terminal.";
const RECENT_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RECORDS: usize = 500;
/// The rows of one load.
const MAX_THREADS: usize = 500;
/// Pi fires no event when its process ends, so a live row is checked again at the next 30 s mark.
const LIVE_CHECK_MS: i64 = 30_000;
/// The file calls at one time.
const FILE_CONCURRENCY: usize = 16;

/// The Pi session IDs that ASB uses as a record file name: Pi's UUIDs and the custom IDs of `--session-id` with no path text.
pub fn is_pi_session_id(id: &str) -> bool {
    is_token(id)
}

/// The window name of `asb-pi-<1 to 8 characters>` that the resume of a session gives its Windows Terminal window.
pub fn is_pi_wt_window(name: &str) -> bool {
    name.strip_prefix("asb-pi-").is_some_and(|id| id.len() <= 8 && is_token(id))
}

/// Only a relative folder can fail: see `path::resolve_dir`.
pub fn pi_agent_dir(env: &Env, home: &str) -> io::Result<String> {
    match js::trim(env_text(env, "PI_CODING_AGENT_DIR")) {
        "" => path::resolve_here(&expand_home(&path::join(&[home, ".pi", "agent"]), home)),
        folder => path::resolve_here(&expand_home(folder, home)),
    }
}

/// As `pi_agent_dir`.
pub fn pi_sessions_dir(env: &Env, home: &str) -> io::Result<String> {
    match js::trim(env_text(env, "PI_CODING_AGENT_SESSION_DIR")) {
        "" => Ok(path::join(&[&pi_agent_dir(env, home)?, "sessions"])),
        folder => path::resolve_here(&expand_home(folder, home)),
    }
}

/// The live records that the ASB Pi extension writes, one per running Pi session.
pub fn pi_records_dir(env: &Env, home: &str, platform: Platform) -> String {
    records_dir("pi", env, home, platform)
}

/// The end of the last task of a live session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastOutcome {
    Unknown,
    Done,
    Failed,
}

/// A valid live record. An empty text is a missing member.
#[derive(Clone, Debug, PartialEq)]
pub struct PiRecord {
    pub working: bool,
    pub last_outcome: LastOutcome,
    pub state_at_ms: f64,
    pub pid: u32,
    pub start_ticks: String,
    pub kitty_window_id: String,
    pub kitty_listen_on: String,
    /// The Windows Terminal window that ASB opened the session in.
    pub wt_window: String,
}

impl PiRecord {
    /// The record of the session `id`, or `None` when it is not valid (`validPiRecord`). Other members are not checked.
    pub fn parse(record: &Value, id: &str) -> Option<Self> {
        let text = |key: &str| record.get(key)?.as_str();
        let optional = |key: &str, valid: fn(&str) -> bool| match record.get(key) {
            None => Some(String::new()),
            Some(value) => value.as_str().filter(|value| valid(value)).map(str::to_owned),
        };
        if text("sessionId")? != id {
            return None;
        }
        let working = match text("state")? {
            "idle" => false,
            "working" => true,
            _ => return None,
        };
        let last_outcome = match text("lastOutcome")? {
            "" => LastOutcome::Unknown,
            "done" => LastOutcome::Done,
            "failed" => LastOutcome::Failed,
            _ => return None,
        };
        let is_listen_on = |value: &str| js::utf16_len(value) <= MAX_LISTEN_ON && is_kitty_listen_on(value);
        // Windows Terminal gives each session a GUID.
        optional("wtSession", is_uuid)?;
        Some(Self {
            working,
            last_outcome,
            state_at_ms: record.get("stateAtMs")?.as_f64().filter(|at_ms| *at_ms > 0.0)?,
            // No system has a larger PID, so that record is valid but never live.
            pid: record.get("piPid")?.as_f64().filter(|pid| pid.fract() == 0.0 && *pid > 1.0)? as u32,
            start_ticks: text("piStartTicks").filter(|ticks| is_digits(ticks, 20))?.to_owned(),
            kitty_window_id: optional("kittyWindowId", |value| is_digits(value, 10))?,
            kitty_listen_on: optional("kittyListenOn", is_listen_on)?,
            wt_window: optional("wtWindow", is_pi_wt_window)?,
        })
    }
}

/// The start time of a process, or `None` when it does not run.
pub type StartOf = Box<dyn Fn(u32) -> Option<String> + Send + Sync>;
/// The file of a program on PATH.
pub type FindExecutable = Box<dyn Fn(&str) -> io::Result<Option<String>> + Send + Sync>;

/// `process_start`, or its Windows form. It is the `start_of` of each function here outside tests.
pub fn default_start_of(platform: Platform) -> StartOf {
    if platform.is_windows() {
        Box::new(|pid| windows_process_start(pid, pid_alive, &run_command, js::now_ms()))
    } else {
        Box::new(process_start)
    }
}

/// A record counts only while its Pi process runs with the same start time. A stale record is ignored, never deleted.
fn live_record(
    records_dir: &str,
    id: &str,
    platform: Platform,
    start_of: impl Fn(u32) -> Option<String>,
) -> Option<PiRecord> {
    let record = read_record(path::join(&[records_dir, &format!("{id}.json")]), platform)?;
    PiRecord::parse(&record, id).filter(|record| start_of(record.pid).as_ref() == Some(&record.start_ticks))
}

/// A kitty window of the Pi process, and the PID of the kitty: its kitty ancestor, then the same checks as an agy window.
fn pi_focus_target(record: &PiRecord, proc_dir: &str) -> Option<(KittyTarget, u32)> {
    let PiRecord { pid, kitty_window_id: window_id, kitty_listen_on: listen_on, .. } = record;
    if window_id.is_empty() || listen_on.is_empty() {
        return None;
    }
    let kitty_pid = kitty_ancestor(*pid, proc_dir)?;
    let record = KittyRecord { pid: *pid, window_id, kitty_pid: &kitty_pid.to_string(), listen_on };
    Some((kitty_focus_target(&record, proc_dir)?, kitty_pid))
}

/// The open of a focusable Pi row: the record is read and checked again now; any failure is the one open error. `exec` is `default_kitty`
/// outside tests.
pub fn focus_pi_in_kitty<E>(
    records_dir: &str,
    id: &str,
    proc_dir: &str,
    start_of: impl Fn(u32) -> Option<String>,
    exec: impl Fn(&[&str]) -> Result<String, E>,
) -> Result<KittyFocus, OpenError> {
    let focus = || {
        let record = is_pi_session_id(id).then(|| live_record(records_dir, id, Platform::Linux, start_of))??;
        let (target, kitty_pid) = pi_focus_target(&record, proc_dir)?;
        Some(KittyFocus { kitty_pid: Some(kitty_pid), title: focus_kitty_target(&target, exec).ok()? })
    };
    focus().ok_or_else(|| OpenError(PI_FOCUS_ERROR.to_owned()))
}

/// Windows Terminal has no tab lookup: a command on the named window that ASB opened the session in brings that window to the front.
/// `start` starts a detached program with no input and output and a normal window, and does not wait for its end.
pub fn focus_pi_in_windows_terminal(
    records_dir: &str,
    id: &str,
    start_of: impl Fn(u32) -> Option<String>,
    find_executable: impl FnOnce(&str) -> io::Result<Option<String>>,
    start: impl FnOnce(&str, &[&str]) -> io::Result<()>,
) -> Result<(), OpenError> {
    let focus = || {
        let record = is_pi_session_id(id).then(|| live_record(records_dir, id, Platform::Windows, start_of))??;
        let window = Some(&*record.wt_window).filter(|window| !window.is_empty())?;
        let wt = find_executable("wt").ok()??;
        start(&wt, &["-w", window, "focus-tab", "--target", "0"]).ok()
    };
    focus().ok_or_else(|| OpenError(PI_WT_FOCUS_ERROR.to_owned()))
}

/// The live state of a valid record. Without one, the file rules stay: never Working, and no attention or sound.
fn apply_live(thread: &mut Thread, record: &PiRecord, now_ms: i64, can_focus: bool) {
    let at_ms = record.state_at_ms;
    let status = |state, reason: &str| Some(ThreadStatus { state, reason: reason.to_owned() });
    thread.live = true;
    thread.updated_at_ms = thread.updated_at_ms.max(at_ms);
    thread.transcript_activity_at_ms = thread.transcript_activity_at_ms.max(at_ms);
    thread.cli_process_check_at_ms = ((now_ms.div_euclid(LIVE_CHECK_MS) + 1) * LIVE_CHECK_MS) as f64;
    thread.can_focus = can_focus;
    thread.lifecycle_running = Some(record.working);
    if record.working {
        thread.agent_started_at_ms = at_ms;
        thread.agent_activity_at_ms = Some(at_ms);
        thread.latest_lifecycle_at_ms = at_ms;
        thread.pi_status = status("working", "The Pi session works on a task.");
        return;
    }
    let (kind, reason) = match record.last_outcome {
        LastOutcome::Unknown => ("", "The last task ended."),
        LastOutcome::Done => ("task_complete", "The last task ended."),
        LastOutcome::Failed => ("failed", "The last task failed."),
    };
    thread.pi_status = status("idle", reason);
    if !kind.is_empty() {
        thread.latest_lifecycle_kind = kind.to_owned();
        thread.latest_lifecycle_at_ms = at_ms;
        thread.latest_task_ended_at_ms = at_ms;
    }
}

/// A first line that is no JSON, or a time that JavaScript cannot read as a text. The file is read again at each scan.
struct UnreadableSession;

impl From<js::JsonSyntaxError> for UnreadableSession {
    fn from(_: js::JsonSyntaxError) -> Self {
        Self
    }
}

impl From<NoPrimitive> for UnreadableSession {
    fn from(_: NoPrimitive) -> Self {
        Self
    }
}

/// `Date.parse(entry.timestamp) || 0`
fn timestamp(entry: &Value) -> Result<f64, NoPrimitive> {
    let Some(timestamp) = entry.get("timestamp") else { return Ok(0.0) };
    Ok(js::date_parse(&js::try_string_of(timestamp)?).unwrap_or(0) as f64)
}

/// The row of a session file, or `None` for a file with no good header. A lone surrogate in the ID is U+FFFD, so two IDs that differ only there
/// are one ID (D-37). Pi makes UUIDs.
fn parse_session(text: &str, file: &str, mtime_ms: f64) -> Result<Option<Thread>, UnreadableSession> {
    let mut lines = text.split('\n');
    let header = js::parse(lines.next().unwrap_or_default())?;
    let text_of = |key: &str| header.get(key).and_then(Value::as_str);
    let (Some("session"), Some(id), Some(cwd)) = (text_of("type"), text_of("id"), text_of("cwd")) else {
        return Ok(None);
    };
    if js::trim(id).is_empty() || !path::is_absolute(cwd) {
        return Ok(None);
    }
    let (mut title, mut model, mut updated_at_ms, mut closed) = (String::new(), String::new(), 0.0, false);
    for line in lines {
        let Ok(entry) = js::parse(line) else { continue };
        let at_ms = timestamp(&entry)?;
        if at_ms != 0.0 {
            updated_at_ms = at_ms;
        }
        let kind = entry.get("type").and_then(Value::as_str);
        // Pi treats the latest session_info as the name, and an empty one clears it.
        if kind == Some("session_info")
            && let Some(name) = entry.get("name").and_then(Value::as_str)
        {
            title = claude_title(name);
        }
        let Some(message) = entry.get("message").filter(|message| kind == Some("message") && js::truthy(message))
        else {
            continue;
        };
        let text_of = |key: &str| message.get(key).and_then(Value::as_str);
        let is_answer = text_of("role") == Some("assistant");
        closed = is_answer && matches!(text_of("stopReason"), Some("stop" | "length" | "error" | "aborted"));
        if is_answer {
            model = match (text_of("provider"), text_of("model")) {
                (Some(provider), Some(name)) => format!("{provider}/{name}"),
                _ => String::new(),
            };
        }
    }
    if title.is_empty() {
        title = format!("Pi session {}", js::utf16_slice(id, 0, Some(8)));
    }
    if updated_at_ms == 0.0 {
        updated_at_ms = mtime_ms;
    }
    // A file alone never makes a row Working or raises Done, Failed, or Needs input: only a live record of the ASB Pi extension does.
    let (state, reason) = if closed {
        ("idle", "The last task ended.")
    } else {
        ("unknown", "No live Pi process is known for this session.")
    };
    Ok(Some(Thread {
        id: format!("pi:{id}"),
        external_id: id.to_owned(),
        provider: "pi".to_owned(),
        provider_label: "Pi".to_owned(),
        source: "pi".to_owned(),
        surface: "cli".to_owned(),
        title,
        cwd: cwd.to_owned(),
        project_name: project_name_from_cwd(cwd, "Pi").to_owned(),
        model,
        created_at_ms: timestamp(&header)?,
        updated_at_ms,
        transcript_activity_at_ms: updated_at_ms,
        pi_status: Some(ThreadStatus { state, reason: reason.to_owned() }),
        pi_session_file: Some(file.to_owned()),
        ..Thread::default()
    }))
}

/// A session file as the scan saw it.
struct SessionFile {
    file: String,
    size: u64,
    mtime_ms: f64,
}

struct Kept {
    size: u64,
    mtime_ms: f64,
    /// `None` for a file with no good header.
    thread: Option<Arc<Thread>>,
}

pub struct PiReader {
    /// `pi_records_dir` outside tests.
    pub records_dir: String,
    /// `/proc` outside tests.
    pub proc_dir: String,
    /// The Windows rules look for a Windows Terminal window, and the others for a kitty window.
    pub platform: Platform,
    pub start_of: StartOf,
    pub find_executable: FindExecutable,
    /// The rows without a live state, by file: metadata only. All Pi folders share them, and a load keeps only its own files.
    kept: Mutex<HashMap<String, Kept>>,
}

impl PiReader {
    pub fn new(env: &Env, home: &str, platform: Platform) -> Self {
        let search_env = env.clone();
        Self {
            records_dir: pi_records_dir(env, home, platform),
            proc_dir: "/proc".to_owned(),
            platform,
            start_of: default_start_of(platform),
            find_executable: Box::new(move |name| find_executable(name, platform, &search_env)),
            kept: Mutex::default(),
        }
    }

    fn kept(&self) -> MutexGuard<'_, HashMap<String, Kept>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The newest `max_count` sessions of the last 7 days, by the time of their files.
    pub fn load_sessions(&self, data_dir: &str, now_ms: i64, max_count: usize) -> Result<Loaded, LoadError> {
        let entries = match read_dir_entries(data_dir) {
            Ok(entries) => entries,
            Err(error) if error_code(&error) == "ENOENT" => {
                let provider = ProviderState {
                    installed: false,
                    status: ProviderStatus::Missing,
                    thread_count: Some(0),
                    ..ProviderState::default()
                };
                return Ok(Loaded { provider, threads: Threads::new() });
            }
            Err(error) => return Err(error.into()),
        };
        let recent = recent_files(data_dir, &entries, now_ms)?;
        let live = self.live_records();
        let mut wt = None;
        let mut threads = Threads::new();
        let mut retained = HashSet::new();
        for candidate in recent {
            if threads.len() >= max_count {
                break;
            }
            let thread = self.read_session(&candidate);
            retained.insert(candidate.file);
            let Some(mut thread) = thread else { continue };
            if let Some(record) = live.get(&thread.external_id) {
                let can_focus = if self.platform.is_windows() {
                    !record.wt_window.is_empty() && self.has_windows_terminal(&mut wt)?
                } else {
                    pi_focus_target(record, &self.proc_dir).is_some()
                };
                // A copy: the live state goes on the returned row, never on the kept one.
                apply_live(Arc::make_mut(&mut thread), record, now_ms, can_focus);
            }
            threads.push(thread);
        }
        self.kept().retain(|file, _| retained.contains(file));
        let provider = ProviderState { thread_count: Some(threads.len()), ..ProviderState::default() };
        Ok(Loaded { provider, threads })
    }

    /// One search for each load.
    fn has_windows_terminal(&self, found: &mut Option<bool>) -> io::Result<bool> {
        if let Some(found) = *found {
            return Ok(found);
        }
        Ok(*found.insert((self.find_executable)("wt")?.is_some()))
    }

    /// The newest 500 record files by time (at most 16 KiB each); a bad file is skipped.
    fn live_records(&self) -> HashMap<String, PiRecord> {
        let names: Vec<String> = read_dir_sorted(&self.records_dir)
            .unwrap_or_default()
            .iter()
            .filter_map(|name| name.strip_suffix(".json").filter(|id| is_pi_session_id(id)))
            .map(str::to_owned)
            .collect();
        let times = map_with_concurrency(&names, FILE_CONCURRENCY, |id, _| {
            let info =
                uninterrupted(|| fs::symlink_metadata(path::join(&[&self.records_dir, &format!("{id}.json")]))).ok()?;
            info.is_file().then(|| mtime_ms(&info))
        });
        let mut files: Vec<(String, f64)> =
            names.into_iter().zip(times).filter_map(|(id, time)| Some((id, time?))).collect();
        files.sort_by(|a, b| b.1.total_cmp(&a.1));
        files.truncate(MAX_RECORDS);
        let records = map_with_concurrency(&files, FILE_CONCURRENCY, |(id, _), _| {
            live_record(&self.records_dir, id, self.platform, &self.start_of)
        });
        files.into_iter().zip(records).filter_map(|((id, _), record)| Some((id, record?))).collect()
    }

    /// The row of a session file, from the last read when its size and time are the same. `None` when it cannot be read or is no session.
    fn read_session(&self, session: &SessionFile) -> Option<Arc<Thread>> {
        let SessionFile { ref file, size, mtime_ms } = *session;
        if let Some(kept) = self.kept().get(file).filter(|kept| kept.size == size && kept.mtime_ms == mtime_ms) {
            return kept.thread.clone();
        }
        // Bound the read even if Pi appends during the scan.
        let mut bytes = vec![0; usize::try_from(size).ok()?];
        File::open(file).ok()?.read_exact(&mut bytes).ok()?;
        let thread = parse_session(&String::from_utf8_lossy(&bytes), file, mtime_ms).ok()?.map(Arc::new);
        self.kept().insert(file.clone(), Kept { size, mtime_ms, thread: thread.clone() });
        thread
    }
}

impl SourceReader for PiReader {
    fn load(&self, source: &ReaderSource, _scan: &FileScan, now_ms: i64) -> Result<Loaded, LoadError> {
        self.load_sessions(&source.data_dir, now_ms, MAX_THREADS)
    }

    /// Nothing to do: each load looks at the size and time of each file.
    fn invalidate(&self, _change: Option<&FileChange>) {}

    /// Nothing to do: each load drops the rows of all other files.
    fn retain_sources(&self, _sources: &[ReaderSource]) {}
}

/// The session files in the folder and in its direct subfolders that changed in the last 7 days, the newest one first.
fn recent_files(data_dir: &str, entries: &[FolderEntry], now_ms: i64) -> io::Result<Vec<SessionFile>> {
    let mut files = Vec::new();
    let mut collect = |folder: &str, entries: &[FolderEntry]| -> io::Result<()> {
        for entry in entries.iter().filter(|entry| entry.file_type.is_file() && entry.name.ends_with(".jsonl")) {
            files.push(path::resolve_here(&path::join(&[folder, &entry.name]))?);
        }
        Ok(())
    };
    collect(data_dir, entries)?;
    for entry in entries.iter().filter(|entry| entry.file_type.is_dir()) {
        let folder = path::join(&[data_dir, &entry.name]);
        collect(&folder, &read_dir_entries(&folder).unwrap_or_default())?;
    }
    let found = map_with_concurrency(&files, FILE_CONCURRENCY, |file, _| {
        let info = uninterrupted(|| fs::symlink_metadata(file)).ok()?;
        let (size, mtime_ms) = (info.len(), mtime_ms(&info));
        let is_recent = info.is_file() && size <= MAX_BYTES && now_ms as f64 - mtime_ms <= RECENT_MS;
        is_recent.then(|| SessionFile { file: file.clone(), size, mtime_ms })
    });
    let mut recent: Vec<SessionFile> = found.into_iter().flatten().collect();
    recent.sort_by(|a, b| b.mtime_ms.total_cmp(&a.mtime_ms));
    Ok(recent)
}
