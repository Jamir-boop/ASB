//! Phone file attachments (`src/phone-files.mjs`): raw file upload body rules, safe file naming, owner-only storage under
//! `<state dir>/phone-files/<32-hex>/<safe name>`, per-device limits, 200 MB folder cap with eviction, and retention sweep
//! (10 minutes unsent, 7 days sent). Nothing is logged and no file bytes are kept in memory after write.
//!
//! The engine has the timers: the end of a slow upload after `UPLOAD_TIMEOUT_MS`, and a sweep at the start and each `SWEEP_INTERVAL_MS`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, DirBuilder, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;
use regex::Regex;

use crate::data_cache::mtime_ms;
use crate::folder::read_dir_sorted;
use crate::js;
use crate::path;
use crate::platform::{Env, Platform, current_env, env_text};
use crate::process::{RunError, RunOptions, RunOutput, random_hex, run_command};
use crate::runtime_text::{SystemCall as _, uninterrupted};
use crate::safe_file::{close_file, create_private_dir, set_file_time, set_mode};
use crate::uri::decode_component;

pub const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_NAME_HEADER_BYTES: usize = 1024;
pub const MAX_NAME_BYTES: usize = 255;
pub const MAX_BASE_POINTS: usize = 100;
pub const UPLOAD_TIMEOUT_MS: i64 = 60_000;
/// The time limit of an upload that goes on to another machine or to the engine.
pub const FILES_PROXY_TIMEOUT_MS: i64 = 90_000;
/// The uploads of one phone in `RATE_WINDOW_MS`.
pub const RATE_LIMIT: usize = 80;
pub const RATE_WINDOW_MS: i64 = 60_000;
/// The phones whose uploads are counted.
pub const RATE_MAP_LIMIT: usize = 256;
pub const FOLDER_CAP_BYTES: u64 = 200 * 1024 * 1024;
pub const FOLDER_CAP_COUNT: usize = 2000;
pub const UNSENT_TTL_MS: i64 = 60 * 60_000;
pub const SENT_TTL_MS: i64 = 7 * 24 * 60 * 60_000;
pub const SWEEP_INTERVAL_MS: i64 = 60 * 60_000;
pub const MAX_FILES_PER_MESSAGE: usize = 4;

pub const INVALID_FILE: &str = "Invalid file.";
pub const FILE_TOO_LARGE: &str = "The file is too large.";
pub const UPLOAD_SLOW: &str = "The upload took too long.";
pub const TOO_MANY_FILES: &str = "Too many files. Try again in a minute.";
pub const FILE_IN_FLIGHT: &str = "A file is being sent.";
pub const FOLDER_FULL: &str = "The phone files folder is full.";
pub const FILE_MISSING: &str = "A file is missing. Attach it again.";

pub const ALLOWED_EXTENSIONS: [&str; 13] =
    ["png", "jpg", "jpeg", "webp", "gif", "heic", "pdf", "txt", "md", "json", "csv", "log", "zip"];
const SENT_MARKER: &str = ".sent";

/// `^[0-9a-f]{32}$`
pub fn valid_file_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// An HTTP status and the text for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRefusal {
    pub status: u16,
    pub message: &'static str,
}

const fn refusal(status: u16, message: &'static str) -> FileRefusal {
    FileRefusal { status, message }
}

/// The answer to an upload that is not done after `UPLOAD_TIMEOUT_MS`.
pub const SLOW_UPLOAD: FileRefusal = refusal(408, UPLOAD_SLOW);
/// The answer to an upload whose connection ends early.
pub const BROKEN_UPLOAD: FileRefusal = refusal(400, INVALID_FILE);
const TOO_LARGE: FileRefusal = refusal(413, FILE_TOO_LARGE);
const FULL: FileRefusal = refusal(507, FOLDER_FULL);

impl fmt::Display for FileRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message)
    }
}

impl std::error::Error for FileRefusal {}

/// Percent-encoded UTF-8 header: at most 1024 bytes raw, 1 to 255 bytes after decode, valid UTF-8.
pub fn decode_file_name(header: &str) -> Option<String> {
    if header.is_empty() || header.len() > MAX_NAME_HEADER_BYTES {
        return None;
    }
    decode_component(header).filter(|name| (1..=MAX_NAME_BYTES).contains(&name.len()))
}

fn trim_dots(text: &str) -> &str {
    text.trim_matches(is_dot_or_space)
}

fn is_dot_or_space(char: char) -> bool {
    char == '.' || js::is_white_space(char)
}

/// A name that Windows keeps for a device.
fn is_windows_reserved(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || name
            .strip_prefix("COM")
            .or_else(|| name.strip_prefix("LPT"))
            .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']))
}

/// Safe file name: base name only, control and Windows forbidden characters removed, no leading dot, trailing dots/spaces stripped, at
/// most 100 code points before extension, Windows reserved base names refused, lowercase extension in `ALLOWED_EXTENSIONS` else
/// `file.bin`, empty/refused base -> `file.<ext>`.
pub fn safe_file_name(raw: &str) -> String {
    let bad = |char: char| {
        char.is_control()
            || matches!(char, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    };
    let segment: String =
        raw.rsplit(['\\', '/']).next().unwrap_or_default().chars().filter(|char| !bad(*char)).collect();
    let Some((base, extension)) = trim_dots(&segment).rsplit_once('.').filter(|(base, _)| !base.is_empty()) else {
        return "file.bin".to_owned();
    };
    let extension = extension.to_lowercase();
    let is_safe_ext = (1..=16).contains(&extension.len())
        && extension.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    if !is_safe_ext {
        return "file.bin".to_owned();
    }
    let mut single_dots = String::with_capacity(base.len());
    for char in base.chars() {
        if char != '.' || !single_dots.ends_with('.') {
            single_dots.push(char);
        }
    }
    let short: String = single_dots.chars().take(MAX_BASE_POINTS).collect();
    let base = trim_dots(&short);
    // The first part is the complete name when it has no dot.
    if base.is_empty() || is_windows_reserved(base.split('.').next().unwrap_or_default()) {
        return format!("file.{extension}");
    }
    format!("{base}.{extension}")
}

/// Human-readable size for the agent attachment line: always KB or MB.
pub fn format_attachment_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    // Halves go up, as with `toFixed` and `Math.round`.
    if bytes >= MB {
        let tenths = (bytes * 10 + MB / 2) / MB;
        return format!("{}.{} MB", tenths / 10, tenths % 10);
    }
    format!("{} KB", ((bytes + KB / 2) / KB).max(1))
}

/// An attached file as the phone shows it, with no path of the PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub size: u64,
}

/// The new text of a turn. `attachments` is for the turn too; without it the turn gets no such field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedText {
    pub text: String,
    pub attachments: Option<Vec<Attachment>>,
}

const ATTACHED_PREFIX: &str = "Attached file: ";

/// Parses one `Attached file: <absolute path> (<safe name>, <size in KB or MB>)` line: the file and its size as text.
/// Handles names that contain parentheses or commas by matching `<path>` ending with `/<name>` or `\<name>`.
fn parse_attachment_line(line: &str, native: bool) -> Option<(Attachment, String)> {
    static SIZE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r", ([0-9]+(?:\.[0-9]+)?) (B|KB|MB)\)$").expect("a constant pattern"));
    static STORE_PATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\\/]phone-files[\\/][a-f0-9]{32}[\\/][^\\/]+$").expect("a constant pattern"));
    let rest = line.strip_prefix(ATTACHED_PREFIX)?;
    // The prefix has no comma, so the size has the same place in the rest of the line.
    let size = SIZE.captures(rest)?;
    let rest = &rest[..size.get(0)?.start()];
    let named = rest.match_indices(" (").map(|(index, _)| index).find(|index| {
        let name = &rest[index + 2..];
        !name.is_empty() && rest[..*index].strip_suffix(name).is_some_and(|folder| folder.ends_with(['/', '\\']))
    });
    if native && !named.is_some_and(|index| STORE_PATH.is_match(&rest[..index])) {
        return None;
    }
    let split = named.or_else(|| rest.rfind(" (")).filter(|index| *index > 0)?;
    let name = js::trim(&rest[split + 2..]);
    if name.is_empty() || name.chars().count() > MAX_NAME_BYTES || name.contains(['\\', '/']) {
        return None;
    }
    let unit = match &size[2] {
        "B" => 1.0,
        "KB" => 1024.0,
        _ => 1024.0 * 1024.0,
    };
    // `Math.round`, then `Number.isSafeInteger`.
    let bytes = (js::parse_number(&size[1]) * unit).round();
    (bytes < 9_007_199_254_740_992.0).then(|| {
        let attachment = Attachment { name: name.to_owned(), size: bytes as u64 };
        (attachment, format!("{} {}", &size[1], &size[2]))
    })
}

/// Strips the PC path from the phone attachment lines of a turn (`applyPhoneAttachments`); `None` leaves the turn as it is. `is_user` is
/// `turn.role === 'user'`, and `tools` is the version of the chat that has attachments. A native prompt has no header, so it matches only
/// ASB's store paths, and it keeps its attachments as text so that the turn has the same shape as a user turn from the PC.
pub fn apply_phone_attachments(text: &str, is_user: bool, from_phone: bool, tools: bool) -> Option<AttachedText> {
    if !from_phone && !(is_user && text.starts_with(ATTACHED_PREFIX)) {
        return None;
    }
    let lines: Vec<&str> = text.split('\n').collect();
    // Only legacy owner-labeled peer turns had a header on line 0; unlabeled peer turns start with attachments on line 0.
    let first =
        usize::from(!is_user && lines.first().is_some_and(|line| line.starts_with("[Sent from the owner's phone")));
    let mut attachments = Vec::new();
    let mut kept: Vec<String> = lines[..first].iter().map(|line| (*line).to_owned()).collect();
    for line in lines[first..].iter().take(MAX_FILES_PER_MESSAGE) {
        let Some((attachment, size)) = parse_attachment_line(line, is_user) else { break };
        if !tools || is_user {
            kept.push(format!("{ATTACHED_PREFIX}{} ({size})", attachment.name));
        }
        attachments.push(attachment);
    }
    if attachments.is_empty() {
        return None;
    }
    kept.extend(lines[first + attachments.len()..].iter().map(|line| (*line).to_owned()));
    Some(AttachedText { text: kept.join("\n"), attachments: (tools && !is_user).then_some(attachments) })
}

/// A raw upload body as it comes in (`readFileBody`): `begin` checks the headers before any body byte, `push` takes each chunk, and
/// `finish` gives the file. An error ends the upload: drop the value and answer with the error.
#[derive(Debug)]
pub struct FileUpload {
    name: String,
    data: Vec<u8>,
    declared: Option<usize>,
    max_bytes: usize,
}

impl FileUpload {
    /// The `x-asb-file-name` and `content-length` headers. `max_bytes` is `MAX_FILE_BYTES` outside tests.
    pub fn begin(
        name_header: Option<&str>,
        length_header: Option<&str>,
        max_bytes: usize,
    ) -> Result<Self, FileRefusal> {
        let invalid = refusal(400, INVALID_FILE);
        let name = name_header.and_then(decode_file_name).ok_or(invalid)?;
        let declared = length_header.map(|header| declared_length(header, max_bytes)).transpose()?;
        Ok(Self { name, data: Vec::new(), declared, max_bytes })
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<(), FileRefusal> {
        let size = self.data.len() + chunk.len();
        if size > self.max_bytes {
            return Err(TOO_LARGE);
        }
        if self.declared.is_some_and(|declared| size > declared) {
            return Err(refusal(400, INVALID_FILE));
        }
        self.data.extend_from_slice(chunk);
        Ok(())
    }

    /// The decoded name and the bytes.
    pub fn finish(self) -> Result<(String, Vec<u8>), FileRefusal> {
        if self.data.is_empty() || self.declared.is_some_and(|declared| self.data.len() != declared) {
            return Err(refusal(400, INVALID_FILE));
        }
        Ok((self.name, self.data))
    }
}

fn declared_length(header: &str, max_bytes: usize) -> Result<usize, FileRefusal> {
    let digits = js::trim(header);
    let number = js::parse_number(digits);
    let valid = !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && number > 0.0
        && number < 9_007_199_254_740_992.0;
    if !valid {
        Err(refusal(400, INVALID_FILE))
    } else if number > max_bytes as f64 {
        Err(TOO_LARGE)
    } else {
        Ok(number as usize)
    }
}

fn lstat_or_none(target: &str) -> io::Result<Option<Metadata>> {
    match uninterrupted(|| fs::symlink_metadata(target)) {
        Ok(info) => Ok(Some(info)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(error) => Err(error).with_path("lstat", target),
    }
}

/// Opens not through a link in the last part, and with no wait for a pipe.
fn no_follow() -> OpenOptions {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(flags.bits().cast_signed()).mode(0o600);
    }
    options
}

#[derive(PartialEq)]
enum RootState {
    Missing,
    /// A symbolic link or no folder.
    Unsafe,
    Ok,
}

fn root_state(dir: &str) -> io::Result<RootState> {
    Ok(match lstat_or_none(dir)? {
        None => RootState::Missing,
        Some(info) if info.is_dir() => RootState::Ok,
        Some(_) => RootState::Unsafe,
    })
}

/// Safe removal of a single checked 32-hex ID directory: uses lstat, never follows symlinks, never recursive-removes outside.
fn safe_remove_id_dir(dir: &str, id: &str) -> io::Result<bool> {
    if !valid_file_id(id) || root_state(dir)? != RootState::Ok {
        return Ok(false);
    }
    let id_dir = path::join(&[dir, id]);
    if !lstat_or_none(&id_dir)?.is_some_and(|info| info.is_dir()) {
        return Ok(false);
    }
    let Ok(children) = read_dir_sorted(&id_dir) else { return Ok(false) };
    for child in children {
        let child_path = path::join(&[&id_dir, &child]);
        if lstat_or_none(&child_path)?.is_some_and(|info| info.is_file()) {
            let _ = uninterrupted(|| fs::remove_file(&child_path));
        }
    }
    let _ = uninterrupted(|| fs::remove_dir(&id_dir));
    Ok(true)
}

/// One checked 32-hex ID directory.
struct StoredFolder {
    id: String,
    dir_mtime_ms: f64,
    /// The size and the time of the attached file. The size is a number of JavaScript, so that a sum has no overflow.
    file: Option<(f64, f64)>,
    /// The time of the sent marker, or 0.
    sent_at_ms: f64,
}

/// Inspects one ID directory on disk using lstat only. Returns `None` if unsafe/missing.
fn inspect_id_dir(dir: &str, id: String) -> io::Result<Option<StoredFolder>> {
    if !valid_file_id(&id) {
        return Ok(None);
    }
    let id_dir = path::join(&[dir, &id]);
    let Some(info) = lstat_or_none(&id_dir)?.filter(Metadata::is_dir) else { return Ok(None) };
    let Ok(children) = read_dir_sorted(&id_dir) else { return Ok(None) };
    let mut folder = StoredFolder { id, dir_mtime_ms: mtime_ms(&info), file: None, sent_at_ms: 0.0 };
    for child in children {
        let Some(info) = lstat_or_none(&path::join(&[&id_dir, &child]))?.filter(Metadata::is_file) else { continue };
        if child == SENT_MARKER {
            folder.sent_at_ms = mtime_ms(&info);
        } else if !child.starts_with('.') && folder.file.is_none() {
            folder.file = Some((info.len() as f64, mtime_ms(&info)));
        }
    }
    Ok(Some(folder))
}

/// Reads only the bytes validated by the claim, even if a file changes after upload.
pub fn read_claimed_file(file_path: &str, size: u64) -> io::Result<Option<Vec<u8>>> {
    let handle = no_follow().read(true).open(file_path).with_path("open", file_path)?;
    let info = uninterrupted(|| handle.metadata()).with_call("fstat")?;
    if !info.is_file() || info.len() != size || !(1..=MAX_FILE_BYTES as u64).contains(&size) {
        return Ok(None);
    }
    let mut data = Vec::with_capacity(size as usize);
    handle.take(size).read_to_end(&mut data).with_call("read")?;
    Ok((data.len() as u64 == size).then_some(data))
}

/// The upload that goes to the disk, for a test that writes it itself.
pub struct FileWrite<'a> {
    pub temporary_path: &'a str,
    pub final_path: &'a str,
    pub data: &'a [u8],
}

type RunProgram = dyn Fn(&str, &[&str], &RunOptions) -> Result<RunOutput, RunError> + Send + Sync;
type WriteFile = dyn Fn(&FileWrite) -> io::Result<()> + Send + Sync;

/// The settings of the store. `new` has the values of the engine; tests change single members.
pub struct PhoneFilesOptions {
    /// `<state dir>/phone-files`
    pub dir: String,
    pub now: Box<dyn Fn() -> i64 + Send + Sync>,
    pub max_file_bytes: usize,
    pub folder_cap_bytes: u64,
    pub folder_cap_count: usize,
    pub unsent_ttl_ms: i64,
    pub sent_ttl_ms: i64,
    pub platform: Platform,
    pub env: Env,
    pub run: Box<RunProgram>,
    pub write_file: Option<Box<WriteFile>>,
}

impl PhoneFilesOptions {
    pub fn new(dir: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            now: Box::new(js::now_ms),
            max_file_bytes: MAX_FILE_BYTES,
            folder_cap_bytes: FOLDER_CAP_BYTES,
            folder_cap_count: FOLDER_CAP_COUNT,
            unsent_ttl_ms: UNSENT_TTL_MS,
            sent_ttl_ms: SENT_TTL_MS,
            platform: Platform::CURRENT,
            env: current_env(),
            run: Box::new(run_command),
            write_file: None,
        }
    }
}

/// A file of this engine run.
struct Entry {
    name: String,
    size: u64,
    device_id: String,
    uploaded_at_ms: i64,
    sent_at_ms: i64,
    used: bool,
}

#[derive(Default)]
struct Uploads {
    /// The upload times of each phone in the last minute.
    rate: IndexMap<String, Vec<i64>>,
    in_flight: HashSet<String>,
}

struct Inner {
    options: PhoneFilesOptions,
    uploads: Mutex<Uploads>,
    /// The files of this engine run, by ID. Its lock is the queue of all work on the folder.
    entries: Mutex<HashMap<String, Entry>>,
    /// File IDs currently claimed by an in-flight message send so two concurrent sends cannot reuse one ID.
    sending: Mutex<HashSet<String>>,
}

/// The files that the phones sent. A copy is the same store.
#[derive(Clone)]
pub struct PhoneFiles(Arc<Inner>);

/// A stored upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFile {
    pub file_id: String,
    pub name: String,
    pub size: u64,
}

/// The files in the folder now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FolderStatus {
    pub count: usize,
    /// For JSON, `js::number` gives it the form of JavaScript.
    pub bytes: f64,
}

#[derive(Debug)]
pub enum PhoneFileError {
    Refused(FileRefusal),
    /// Another error of the disk, which the baseline throws on.
    Io(io::Error),
}

impl fmt::Display for PhoneFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => refusal.fmt(formatter),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for PhoneFileError {}

impl From<FileRefusal> for PhoneFileError {
    fn from(refusal: FileRefusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<io::Error> for PhoneFileError {
    /// A full disk is a full folder for the user. A used-up quota is not: Node.js has no name for `EDQUOT`, so the check of the baseline
    /// for it never matches.
    fn from(error: io::Error) -> Self {
        if error.kind() == ErrorKind::StorageFull { Self::Refused(FULL) } else { Self::Io(error) }
    }
}

/// A panic in a test closure must not stop the store.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Inner {
    fn is_sending(&self, id: &str) -> bool {
        lock(&self.sending).contains(id)
    }

    fn now_ms(&self) -> i64 {
        (self.options.now)()
    }

    fn ensure_root(&self) -> Result<(), PhoneFileError> {
        let options = &self.options;
        match root_state(&options.dir)? {
            RootState::Ok => return Ok(()),
            RootState::Unsafe => return Err(FULL.into()),
            RootState::Missing => create_private_dir(&options.dir)?,
        }
        if options.platform.is_windows() {
            let user = env_text(&options.env, "USERNAME");
            if !user.is_empty() {
                let rule = format!("{user}:(OI)(CI)F");
                let arguments = [&options.dir, "/inheritance:r", "/grant:r", &rule];
                let _ =
                    (options.run)("icacls", &arguments, &RunOptions { windows_hide: true, ..RunOptions::default() });
            }
        } else {
            let _ = set_mode(&options.dir, 0o700);
        }
        if root_state(&options.dir)? == RootState::Ok { Ok(()) } else { Err(FULL.into()) }
    }

    fn scan_disk(&self) -> io::Result<Vec<StoredFolder>> {
        let dir = &self.options.dir;
        if root_state(dir)? != RootState::Ok {
            return Ok(Vec::new());
        }
        let names = read_dir_sorted(dir).unwrap_or_default();
        names.into_iter().filter_map(|id| inspect_id_dir(dir, id).transpose()).collect()
    }

    /// The file of this folder is sent, and the time from which its age counts.
    fn age_of(folder: &StoredFolder, file_mtime_ms: f64, entry: Option<&Entry>) -> (bool, f64) {
        let sent = entry.map_or(folder.sent_at_ms > 0.0, |entry| entry.used);
        let at_ms = if sent {
            entry.map(|entry| entry.sent_at_ms as f64).filter(|at_ms| *at_ms != 0.0).unwrap_or(folder.sent_at_ms)
        } else {
            entry.map_or(file_mtime_ms, |entry| entry.uploaded_at_ms as f64)
        };
        (sent, at_ms)
    }

    fn sweep(&self, entries: &mut HashMap<String, Entry>) -> io::Result<()> {
        let options = &self.options;
        let now_ms = self.now_ms() as f64;
        let folders = self.scan_disk()?;
        entries.retain(|id, _| folders.iter().any(|folder| folder.id == *id));
        for folder in folders.iter().filter(|folder| !self.is_sending(&folder.id)) {
            let (at_ms, ttl_ms) = match folder.file {
                None => (folder.dir_mtime_ms, options.unsent_ttl_ms),
                Some((_, file_mtime_ms)) => {
                    let (sent, at_ms) = Self::age_of(folder, file_mtime_ms, entries.get(&folder.id));
                    (at_ms, if sent { options.sent_ttl_ms } else { options.unsent_ttl_ms })
                }
            };
            if now_ms - at_ms >= ttl_ms as f64 {
                safe_remove_id_dir(&options.dir, &folder.id)?;
                entries.remove(&folder.id);
            }
        }
        Ok(())
    }

    /// Checks the 200 MB and 2000-folder caps: evicts oldest sent folders first, never an unsent upload younger than 10 minutes.
    /// `now_ms` is the time of the check.
    fn make_room(&self, entries: &mut HashMap<String, Entry>, size: usize, now_ms: f64) -> Result<(), PhoneFileError> {
        struct Evictable {
            id: String,
            size: f64,
            sent: bool,
            at_ms: f64,
        }
        let options = &self.options;
        let folders = self.scan_disk()?;
        let mut total_count = folders.len();
        let mut total_bytes = 0.0;
        let mut evictable = Vec::new();
        for folder in folders {
            let (file_size, file_mtime_ms) = folder.file.unwrap_or((0.0, folder.dir_mtime_ms));
            total_bytes += file_size;
            if self.is_sending(&folder.id) {
                continue;
            }
            let (sent, at_ms) = match (folder.file, entries.get(&folder.id)) {
                (None, entry) => (false, entry.map_or(folder.dir_mtime_ms, |entry| entry.uploaded_at_ms as f64)),
                (_, entry) => Self::age_of(&folder, file_mtime_ms, entry),
            };
            if sent || now_ms - at_ms >= options.unsent_ttl_ms as f64 {
                evictable.push(Evictable { id: folder.id, size: file_size, sent, at_ms });
            }
        }
        evictable.sort_by(|a, b| b.sent.cmp(&a.sent).then(a.at_ms.total_cmp(&b.at_ms)));
        let mut evictable = evictable.into_iter();
        while total_bytes + size as f64 > options.folder_cap_bytes as f64 || total_count + 1 > options.folder_cap_count
        {
            let oldest = evictable.next().ok_or(FULL)?;
            safe_remove_id_dir(&options.dir, &oldest.id)?;
            entries.remove(&oldest.id);
            total_bytes -= oldest.size;
            total_count -= 1;
        }
        Ok(())
    }

    fn write_exclusive_file(&self, id_dir: &str, name: &str, data: &[u8], at_ms: i64) -> io::Result<()> {
        let temporary_path = &path::join(&[id_dir, &format!(".tmp-{}", random_hex(8))]);
        let final_path = &path::join(&[id_dir, name]);
        if let Some(write) = &self.options.write_file {
            return write(&FileWrite { temporary_path, final_path, data });
        }
        let mut handle =
            no_follow().write(true).create_new(true).open(temporary_path).with_path("open", temporary_path)?;
        let written = handle.write_all(data).with_call("write");
        // NFS, SMB, and FUSE can report a full disk only here. This error takes the place of the first one, as in a `finally`.
        close_file(handle)?;
        written?;
        if lstat_or_none(final_path)?.is_some() {
            let _ = uninterrupted(|| fs::remove_file(temporary_path));
            return Err(io::Error::new(ErrorKind::AlreadyExists, "File already exists"));
        }
        uninterrupted(|| fs::rename(temporary_path, final_path)).with_paths("rename", temporary_path, final_path)?;
        // A file that keeps its own time is no error.
        let _ = set_file_time(final_path, at_ms);
        Ok(())
    }

    fn store(&self, device_id: &str, raw_name: &str, data: &[u8]) -> Result<StoredFile, PhoneFileError> {
        let options = &self.options;
        let mut entries = lock(&self.entries);
        if data.is_empty() {
            return Err(refusal(400, INVALID_FILE).into());
        }
        if data.len() > options.max_file_bytes {
            return Err(TOO_LARGE.into());
        }
        let size = data.len() as u64;
        self.ensure_root()?;
        self.sweep(&mut entries)?;
        let now_ms = self.now_ms();
        self.make_room(&mut entries, data.len(), now_ms as f64)?;
        let file_id = random_hex(16);
        let name = safe_file_name(raw_name);
        let id_dir = path::join(&[&options.dir, &file_id]);
        // Exclusive directory creation: fails with EEXIST if ID folder already exists.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&id_dir).with_path("mkdir", &id_dir)?;
        if let Err(error) = self.write_exclusive_file(&id_dir, &name, data, now_ms) {
            safe_remove_id_dir(&options.dir, &file_id)?;
            return Err(error.into());
        }
        let entry = Entry {
            name: name.clone(),
            size,
            device_id: device_id.to_owned(),
            uploaded_at_ms: now_ms,
            sent_at_ms: 0,
            used: false,
        };
        entries.insert(file_id.clone(), entry);
        Ok(StoredFile { file_id, name, size })
    }
}

impl PhoneFiles {
    /// An error when the options have no folder.
    pub fn new(options: PhoneFilesOptions) -> io::Result<Self> {
        if options.dir.is_empty() {
            return Err(io::Error::new(ErrorKind::InvalidInput, "A phone files folder path is needed."));
        }
        Ok(Self(Arc::new(Inner {
            options,
            uploads: Mutex::default(),
            entries: Mutex::default(),
            sending: Mutex::default(),
        })))
    }

    pub fn dir(&self) -> &str {
        &self.0.options.dir
    }

    /// Deletes the files whose time is over.
    pub fn sweep(&self) -> io::Result<()> {
        self.0.sweep(&mut lock(&self.0.entries))
    }

    pub fn receive(&self, device_id: &str, raw_name: &str, data: &[u8]) -> Result<StoredFile, PhoneFileError> {
        let now_ms = self.0.now_ms();
        {
            let Uploads { rate, in_flight } = &mut *lock(&self.0.uploads);
            let times = rate.entry(device_id.to_owned()).or_default();
            times.retain(|at_ms| *at_ms > now_ms - RATE_WINDOW_MS);
            let too_many = times.len() >= RATE_LIMIT;
            let is_in_flight = in_flight.contains(device_id);
            if !too_many && !is_in_flight {
                times.push(now_ms);
            }
            while rate.len() > RATE_MAP_LIMIT {
                rate.shift_remove_index(0);
            }
            if too_many {
                return Err(refusal(429, TOO_MANY_FILES).into());
            }
            if is_in_flight {
                return Err(refusal(409, FILE_IN_FLIGHT).into());
            }
            in_flight.insert(device_id.to_owned());
        }
        let result = self.0.store(device_id, raw_name, data);
        lock(&self.0.uploads).in_flight.remove(device_id);
        result
    }

    /// Validates and claims 1 to 4 file IDs for a message send: same device, uploaded in last 10 minutes, unused, still on disk.
    /// `None` when one of them is not right. The caller must end the claim with `release`, `mark_used`, or `remove`.
    pub fn claim_for_send(&self, device_id: &str, file_ids: &[impl AsRef<str>]) -> io::Result<Option<FileClaim>> {
        let Inner { options, entries, sending, .. } = &*self.0;
        let entries = lock(entries);
        let unique: HashSet<&str> = file_ids.iter().map(AsRef::as_ref).collect();
        if !(1..=MAX_FILES_PER_MESSAGE).contains(&file_ids.len())
            || unique.len() != file_ids.len()
            || root_state(&options.dir)? != RootState::Ok
        {
            return Ok(None);
        }
        let now_ms = self.0.now_ms();
        let mut files = Vec::with_capacity(file_ids.len());
        for file_id in file_ids.iter().map(AsRef::as_ref) {
            if !valid_file_id(file_id) || self.0.is_sending(file_id) {
                return Ok(None);
            }
            let Some(entry) = entries.get(file_id).filter(|entry| {
                entry.device_id == device_id && !entry.used && now_ms - entry.uploaded_at_ms < options.unsent_ttl_ms
            }) else {
                return Ok(None);
            };
            let id_dir = path::join(&[&options.dir, file_id]);
            let file_path = path::join(&[&id_dir, &entry.name]);
            if !lstat_or_none(&id_dir)?.is_some_and(|info| info.is_dir())
                || !lstat_or_none(&file_path)?.is_some_and(|info| info.is_file())
            {
                return Ok(None);
            }
            let (file_id, name) = (file_id.to_owned(), entry.name.clone());
            files.push(ClaimedFile { file_id, name, size: entry.size, path: file_path });
        }
        lock(sending).extend(files.iter().map(|file| file.file_id.clone()));
        Ok(Some(FileClaim { files, store: self.clone(), settled: AtomicBool::new(false) }))
    }

    pub fn status(&self) -> io::Result<FolderStatus> {
        let _entries = lock(&self.0.entries);
        let files = self.0.scan_disk()?.into_iter().filter_map(|folder| folder.file);
        Ok(files.fold(FolderStatus::default(), |status, (size, _)| FolderStatus {
            count: status.count + 1,
            bytes: status.bytes + size,
        }))
    }

    /// Deletes every file, also a claimed one. The status after it is always zero.
    pub fn delete_all(&self) -> io::Result<FolderStatus> {
        let mut entries = lock(&self.0.entries);
        let dir = self.dir();
        if root_state(dir)? == RootState::Ok {
            for id in read_dir_sorted(dir).unwrap_or_default() {
                if safe_remove_id_dir(dir, &id)? {
                    entries.remove(&id);
                }
            }
        }
        Ok(FolderStatus::default())
    }
}

/// A claimed file, with the path for the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedFile {
    pub file_id: String,
    pub name: String,
    pub size: u64,
    pub path: String,
}

/// The files of one message send. The first call of `release`, `mark_used`, or `remove` counts, and the others do nothing.
pub struct FileClaim {
    pub files: Vec<ClaimedFile>,
    store: PhoneFiles,
    settled: AtomicBool,
}

impl FileClaim {
    /// The message did not go out: the files can be sent again.
    pub fn release(&self) {
        if !self.settled.swap(true, SeqCst) {
            self.free();
        }
    }

    fn free(&self) {
        let mut sending = lock(&self.store.0.sending);
        for file in &self.files {
            sending.remove(&file.file_id);
        }
    }

    /// The message went out: the files stay for 7 days.
    pub fn mark_used(&self) {
        let store = &*self.store.0;
        let mut entries = lock(&store.entries);
        if self.settled.swap(true, SeqCst) {
            return;
        }
        let sent_at_ms = store.now_ms();
        self.free();
        for file in &self.files {
            if let Some(entry) = entries.get_mut(&file.file_id) {
                entry.used = true;
                entry.sent_at_ms = sent_at_ms;
            }
            // The marker is for the next engine; this one knows the time.
            let marker = path::join(&[self.store.dir(), &file.file_id, SENT_MARKER]);
            let handle = no_follow().write(true).create(true).truncate(true).open(&marker);
            if handle.and_then(close_file).is_ok() {
                let _ = set_file_time(marker, sent_at_ms);
            }
        }
    }

    /// Only the claim holder can remove copies after the receiving member confirms the send.
    pub fn remove(&self) {
        let mut entries = lock(&self.store.0.entries);
        if self.settled.load(SeqCst) {
            return;
        }
        for file in &self.files {
            entries.remove(&file.file_id);
            let _ = safe_remove_id_dir(self.store.dir(), &file.file_id);
        }
        self.release();
    }
}
