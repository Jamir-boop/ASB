//! The reads of the Codex session logs (rollouts): the tail of a log, the scan of a whole log for what is older than the tail, and the logs that
//! Codex compressed (`src/codex-data.mjs`).

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use regex::Regex;
use serde_json::Value;
use zstd::stream::raw::{Decoder, Operation};

use super::database::THREAD_LIMIT;
use super::positions::{ActivityPositions, GUARD_BYTES, SavedActivity, SavedTail, TailPositions};
use super::signals::{
    Lifecycle, QuestionSignals, Questions, RolloutSignals, SignalParser, Unreadable, event_time_ms, payload_of,
};
use crate::data_cache::{SourceCache, StatSignature, path_signature};
use crate::js::{self, NoPrimitive};
use crate::path;
use crate::positions_api::{PositionSection, PositionSource};
use crate::reader::FileScan;
use crate::runtime_text::{MAX_TEXT_LENGTH, buffer_text};

pub const DEFAULT_INITIAL_BYTES: u64 = 512 * 1024;
pub const DEFAULT_MAX_BYTES: u64 = 16 * 1024 * 1024;
const SCAN_CHUNK_BYTES: i64 = 1024 * 1024;
const SCAN_OVERLAP_BYTES: usize = 256;
/// The longest line that the stream reader of a compressed log keeps.
const STREAM_LINE_BYTES: usize = 1024 * 1024;
/// The read size of `createReadStream` and the output size of the zstd stream of Node.js. The frame rule of `read_compressed` depends on both.
const STREAM_READ_BYTES: usize = 64 * 1024;
const STREAM_OUTPUT_BYTES: usize = 16 * 1024;
const QUESTION_CALL_NEEDLE: &str = "request_user_input";
const QUESTION_CALL_PREFIX_BYTES: usize = 128;

/// The `rollout_path` of a thread. A damaged database can have a BLOB there, whose bytes are the path for Node.js, or a number, which is no
/// path.
#[derive(Clone, Debug, PartialEq)]
pub struct LogPath {
    /// The path as a text, which names the log in the caches.
    name: String,
    file: Option<PathBuf>,
    is_text: bool,
}

impl LogPath {
    /// `None` when the thread has no log.
    pub fn of_column(value: &Value) -> Option<Self> {
        let file = match value {
            Value::String(text) => Some(text.into()),
            Value::Array(bytes) => Some(path_of_bytes(bytes.iter().filter_map(|byte| byte.as_u64()?.try_into().ok()))),
            _ => None,
        };
        js::truthy(value).then(|| Self { name: js::string_of(value).into_owned(), file, is_text: value.is_string() })
    }

    /// The check of a trusted scan is only for a text: `None` where the baseline throws for another path.
    fn can_reuse(&self, scan: &FileScan, is_trusted: bool) -> Option<bool> {
        if self.is_text { Some(scan.can_reuse(&self.name)) } else { (!is_trusted).then_some(false) }
    }
}

#[cfg(unix)]
fn path_of_bytes(bytes: impl Iterator<Item = u8>) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(bytes.collect()).into()
}

#[cfg(not(unix))]
fn path_of_bytes(bytes: impl Iterator<Item = u8>) -> PathBuf {
    String::from_utf8_lossy(&bytes.collect::<Vec<_>>()).into_owned().into()
}

/// The limits of one log read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RolloutOptions<'a> {
    /// The first tail; it doubles to `max_bytes` until it has a user message or a final answer.
    pub initial_bytes: u64,
    pub max_bytes: u64,
    /// The logs that this source keeps in memory, at most 5000.
    pub signal_cache_limit: usize,
    /// The scope of the source, or empty.
    pub cache_scope: &'a str,
}

impl Default for RolloutOptions<'_> {
    fn default() -> Self {
        Self {
            initial_bytes: DEFAULT_INITIAL_BYTES,
            max_bytes: DEFAULT_MAX_BYTES,
            signal_cache_limit: THREAD_LIMIT,
            cache_scope: "",
        }
    }
}

/// The status files of a scan that are no text (see `LogPath`).
#[derive(Default)]
pub(super) struct BlobPaths(Mutex<HashSet<String>>);

impl BlobPaths {
    pub fn contains(&self, file: &str) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).contains(file)
    }

    fn insert(&self, file: &str) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).insert(file.to_owned());
    }
}

/// The work of the reader since its start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodexCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub bytes_read: u64,
    pub decompressions: u64,
    pub lifecycle_bytes_read: u64,
}

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    bytes_read: AtomicU64,
    decompressions: AtomicU64,
    lifecycle_bytes_read: AtomicU64,
}

fn count(counter: &AtomicU64, more: usize) {
    counter.fetch_add(more as u64, Ordering::Relaxed);
}

/// What a result needs for the positions file: the time of the read, and the last bytes of the log.
#[derive(Debug)]
pub(super) struct SavedGuard {
    pub at_ms: i64,
    pub guard: Vec<u8>,
}

impl SavedGuard {
    fn new(guard: Vec<u8>) -> Self {
        Self { at_ms: js::now_ms(), guard }
    }
}

/// The kept signals of a log for one pair of tail limits. An entry never changes.
#[derive(Debug)]
pub(super) struct SignalEntry {
    pub rollout_path: String,
    pub initial_bytes: u64,
    pub max_bytes: u64,
    /// The file that was read.
    file: String,
    pub signature: StatSignature,
    pub signals: Arc<RolloutSignals>,
    pub saved: Option<SavedGuard>,
}

impl SignalEntry {
    pub fn is_compressed(&self) -> bool {
        self.file != self.rollout_path
    }
}

/// The state of a scan at the end of a log. An entry never changes after it is saved: an append works on a copy, so a save of the positions
/// cannot get state past its offset.
#[derive(Debug)]
pub(super) struct ActivityEntry {
    pub signature: StatSignature,
    /// Where the next scan starts. It can be below 0 (RCX-324).
    pub offset: i64,
    pub lifecycle: Lifecycle,
    pub questions: Questions,
    /// The lifecycle was scanned from byte 0. A question-only checkpoint has no valid lifecycle.
    pub full: bool,
    pub saved: Option<SavedGuard>,
}

/// What a scan of the whole log gives to the signals of its tail.
struct Activity {
    lifecycle: Lifecycle,
    questions: QuestionSignals,
}

impl Activity {
    fn new(lifecycle: Lifecycle, questions: &Questions) -> Result<Self, Unreadable> {
        Ok(Self { questions: questions.signals()?, lifecycle })
    }
}

#[derive(Clone)]
struct KeptSignals {
    entry: Arc<SignalEntry>,
    /// The log can have changed, so its state is read again before this is used.
    invalidated: bool,
}

struct State {
    signals: SourceCache<KeptSignals>,
    activity: SourceCache<Arc<ActivityEntry>>,
    /// It goes up at each `invalidate`: a read that began before it can have an old result.
    generation: u64,
    activity_positions: Option<Arc<dyn PositionSource>>,
    tail_positions: Option<Arc<dyn PositionSource>>,
}

impl From<io::Error> for Unreadable {
    fn from(_: io::Error) -> Self {
        Self
    }
}

/// A log that is open for reads at a position, with the rules of `FileHandle.read` of Node.js: -1 is the current position of the file, and
/// a lower one is an error.
struct LogFile(File);

impl LogFile {
    fn open(file_path: impl AsRef<Path>) -> io::Result<Self> {
        File::open(file_path).map(Self)
    }

    fn read_at(&self, buffer: &mut [u8], position: i64) -> io::Result<usize> {
        match u64::try_from(position) {
            #[cfg(unix)]
            Ok(position) => std::os::unix::fs::FileExt::read_at(&self.0, buffer, position),
            #[cfg(windows)]
            Ok(position) => std::os::windows::fs::FileExt::seek_read(&self.0, buffer, position),
            Err(_) if position == -1 => (&self.0).read(buffer),
            Err(_) => Err(io::ErrorKind::InvalidInput.into()),
        }
    }

    /// The last bytes before `size`, or `None` when the file is shorter now.
    fn read_guard(&self, size: i64, bytes: u64, counter: &AtomicU64) -> io::Result<Option<Vec<u8>>> {
        let mut guard = vec![0; bytes as usize];
        let length = self.read_at(&mut guard, size - bytes as i64)?;
        count(counter, length);
        Ok((length == guard.len()).then_some(guard))
    }
}

fn guard_bytes_of(size: i64) -> u64 {
    GUARD_BYTES.min(size.unsigned_abs())
}

/// The last bytes of a file as text, without a first line that is not whole.
#[derive(Debug, PartialEq)]
pub struct Tail {
    pub text: String,
    pub start: u64,
    pub size: u64,
    pub bytes_read: usize,
    /// The last 64 bytes, or `None` when the file is shorter than `size`.
    pub guard: Option<Vec<u8>>,
}

pub fn read_tail(file_path: impl AsRef<Path>, max_bytes: u64, size: u64) -> io::Result<Tail> {
    let start = size.saturating_sub(max_bytes);
    let mut buffer = vec![0; (size - start) as usize];
    let bytes_read = LogFile::open(file_path)?.read_at(&mut buffer, start as i64)?;
    let guard =
        (bytes_read == buffer.len()).then(|| buffer[bytes_read.saturating_sub(GUARD_BYTES as usize)..].to_vec());
    let text = String::from_utf8_lossy(&buffer[..bytes_read]);
    let text = match text.split_once('\n') {
        Some((_, lines)) if start > 0 => lines.to_owned(),
        _ => text.into_owned(),
    };
    Ok(Tail { text, start, size, bytes_read, guard })
}

/// The file of a log now. Codex deletes the plain log when it compresses it and keeps the plain path in its database; the plain log wins when
/// both exist.
fn log_file(rollout_path: &str, plain_file: &Path) -> io::Result<(String, StatSignature)> {
    match path_signature(plain_file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let file = format!("{rollout_path}.zst");
            path_signature(&file).map(|signature| (file, signature)).map_err(|_| error)
        }
        result => result.map(|signature| (rollout_path.to_owned(), signature)),
    }
}

/// The scan of a whole log looks only at the lines with these texts: a turn event, a token_count line with a usage window (a line without one
/// cannot change the window record), and a question, an answer, or a user message.
static SCAN_LINE: LazyLock<Regex> = LazyLock::new(|| {
    let text = [
        r#""type"<s>*:<s>*"(?:task_started|task_complete|turn_aborted|turn_cancelled|task_cancelled|cancelled)""#,
        r#""used_percent"<s>*:<s>*-?[0-9]"#,
        "request_user_input|function_call_output|send_user_message_question_reply",
        r#""type"<s>*:<s>*"user_message"|"role"<s>*:<s>*"user""#,
    ];
    Regex::new(&text.join("|").replace("<s>", r"[\s\u{feff}--\u{85}]")).expect("a constant pattern")
});

/// The state of a running scan.
struct Scan {
    lifecycle: Lifecycle,
    questions: Questions,
}

impl Scan {
    /// One line of the file. The baseline splits it again at the other line breaks of `node:readline`.
    fn apply_line(&mut self, bytes: &[u8]) -> Result<(), Unreadable> {
        let text = buffer_text(bytes)?;
        for line in text.split(OTHER_LINE_BREAKS).filter(|line| SCAN_LINE.is_match(line)) {
            // A value that makes the baseline throw ends only its line, and what the line changed before stays.
            let _ = self.apply_entry(line);
        }
        Ok(())
    }

    fn apply_entry(&mut self, line: &str) -> Result<(), NoPrimitive> {
        let Ok(event) = js::parse(line) else { return Ok(()) };
        let Some(payload) = payload_of(&event) else { return Ok(()) };
        let at_ms = event_time_ms(&event)?;
        self.lifecycle.apply(payload, at_ms)?;
        self.questions.apply(payload, at_ms)?;
        Ok(())
    }
}

const OTHER_LINE_BREAKS: [char; 3] = ['\r', '\u{2028}', '\u{2029}'];

/// The bytes of the last line that the next scan reads again: its last piece, or the one before when the last one is empty.
fn unfinished_bytes(last_line: &[u8]) -> i64 {
    let text = String::from_utf8_lossy(last_line);
    if text.ends_with('\r') {
        return 0;
    }
    // The length is the one of the decoded text, as in the baseline (RCX-323).
    text.rsplit(OTHER_LINE_BREAKS).take(2).find(|piece| !piece.is_empty()).map_or(0, |piece| piece.len() as i64)
}

fn newline_in(bytes: &[u8]) -> Option<usize> {
    bytes.iter().position(|byte| *byte == b'\n')
}

fn last_newline_in(bytes: &[u8]) -> Option<usize> {
    bytes.iter().rposition(|byte| *byte == b'\n')
}

/// The first question call of a chunk that is after `from`: the needle after a JSON key `name`.
/// shortcut: a "name" key written with JSON escapes is not found, upgrade if a Codex writer emits one. White space that fills the window counts
/// as a hit.
fn question_call_in(chunk: &[u8], from: usize) -> Option<usize> {
    use regex::bytes::Regex;
    static NEEDLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(QUESTION_CALL_NEEDLE).expect("a constant pattern"));
    // The baseline reads these bytes as Latin-1, where only 0xA0 is one more white space.
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        let text = r#"(?-u)(?:"name"<s>*:|[<s>:]{100})<s>*"(?:functions\.)?$"#;
        Regex::new(&text.replace("[<s>", r"[\t-\r \xa0").replace("<s>", r"[\t-\r \xa0]")).expect("a constant pattern")
    });
    let mut from = from;
    while let Some(hit) = NEEDLE.find_at(chunk, from).map(|hit| hit.start()) {
        if PREFIX.is_match(&chunk[hit.saturating_sub(QUESTION_CALL_PREFIX_BYTES)..hit]) {
            return Some(hit);
        }
        from = hit + 1;
    }
    None
}

/// The lines of a compressed log, one at a time, so memory stays at one line.
/// shortcut: a line longer than 1 MiB is skipped (a huge tool output or pasted prompt), upgrade if a lifecycle line can be that long.
#[derive(Default)]
struct StreamLines {
    parser: SignalParser,
    pending: Vec<u8>,
    skipping: bool,
}

impl StreamLines {
    fn push(&mut self, mut bytes: &[u8]) -> Result<(), NoPrimitive> {
        while let Some(newline) = newline_in(bytes) {
            self.take(&bytes[..newline]);
            self.end_line()?;
            bytes = &bytes[newline + 1..];
        }
        self.take(bytes);
        Ok(())
    }

    fn take(&mut self, piece: &[u8]) {
        self.skipping |= self.pending.len() + piece.len() > STREAM_LINE_BYTES;
        if self.skipping {
            self.pending.clear();
        } else {
            self.pending.extend_from_slice(piece);
        }
    }

    fn end_line(&mut self) -> Result<(), NoPrimitive> {
        if !self.skipping {
            self.parser.line(&String::from_utf8_lossy(&self.pending))?;
        }
        self.skipping = false;
        self.pending.clear();
        Ok(())
    }
}

/// Reads the session logs and keeps their signals and scan states in memory.
pub struct RolloutReader {
    state: Mutex<State>,
    counters: Counters,
}

impl Default for RolloutReader {
    fn default() -> Self {
        let state = State {
            signals: SourceCache::new(THREAD_LIMIT),
            activity: SourceCache::new(THREAD_LIMIT),
            generation: 0,
            activity_positions: None,
            tail_positions: None,
        };
        Self { state: Mutex::new(state), counters: Counters::default() }
    }
}

impl RolloutReader {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn stats(&self) -> CodexCacheStats {
        let value = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        CodexCacheStats {
            hits: value(&self.counters.hits),
            misses: value(&self.counters.misses),
            bytes_read: value(&self.counters.bytes_read),
            decompressions: value(&self.counters.decompressions),
            lifecycle_bytes_read: value(&self.counters.lifecycle_bytes_read),
        }
    }

    /// The sections `codex` and `codexTail` of the positions file.
    pub fn position_sections(self: &Arc<Self>) -> [Arc<dyn PositionSection>; 2] {
        [Arc::new(ActivityPositions(self.clone())), Arc::new(TailPositions(self.clone()))]
    }

    pub(super) fn use_activity_positions(&self, source: Option<Arc<dyn PositionSource>>) {
        self.state().activity_positions = source;
    }

    pub(super) fn use_tail_positions(&self, source: Option<Arc<dyn PositionSource>>) {
        self.state().tail_positions = source;
    }

    pub(super) fn activity_entries(&self) -> Vec<(String, Arc<ActivityEntry>)> {
        self.state().activity.iter().map(|(path, entry)| (path.clone(), entry.clone())).collect()
    }

    pub(super) fn signal_entries(&self) -> Vec<Arc<SignalEntry>> {
        self.state().signals.iter().map(|(_, kept)| kept.entry.clone()).collect()
    }

    /// The number of `invalidate` calls.
    pub(super) fn generation(&self) -> u64 {
        self.state().generation
    }

    /// Marks the kept signals of a log, of each log in a folder, or of all logs. The scan states stay: each scan compares the file first.
    pub fn invalidate(&self, file_path: Option<&str>) {
        let mut state = self.state();
        state.generation += 1;
        for (_, kept) in state.signals.iter_mut() {
            let is_in = |folder: &str| {
                kept.entry
                    .rollout_path
                    .strip_prefix(folder)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(path::SEP))
            };
            if file_path.is_none_or(is_in) {
                kept.invalidated = true;
            }
        }
    }

    pub fn retain_scopes(&self, scopes: &[String]) {
        let mut state = self.state();
        state.signals.retain_scopes(scopes.iter().cloned());
        state.activity.retain_scopes(scopes.iter().cloned());
    }

    /// The signals of a log. A log that cannot be read has empty signals, which show the card as Unknown, and the mark `unreadable`, which lets
    /// the source status say why.
    pub fn read(&self, rollout_path: &str, options: &RolloutOptions, scan: &FileScan) -> Arc<RolloutSignals> {
        LogPath::of_column(&rollout_path.into())
            .map_or_else(Arc::default, |path| self.read_log(&path, options, scan, false))
    }

    /// `read` for a column of a database. `is_trusted` is for `LogPath::can_reuse`.
    pub fn read_log(
        &self,
        path: &LogPath,
        options: &RolloutOptions,
        scan: &FileScan,
        is_trusted: bool,
    ) -> Arc<RolloutSignals> {
        // The scan knows the log before its read ends, because another source can finish its load in this time.
        let note = |file: &str, signature| {
            if !path.is_text {
                scan.shared::<BlobPaths>().insert(file);
            }
            scan.note_status_file(file, signature);
        };
        LogRead::new(self, path, options)
            .and_then(|log| log.signals(path.can_reuse(scan, is_trusted), note))
            .unwrap_or_else(|Unreadable| Arc::new(unreadable_signals()))
    }
}

fn unreadable_signals() -> RolloutSignals {
    RolloutSignals { unreadable: true, ..RolloutSignals::default() }
}

/// One read of one log.
struct LogRead<'a> {
    reader: &'a RolloutReader,
    rollout_path: &'a str,
    plain_file: &'a Path,
    initial_bytes: u64,
    max_bytes: u64,
    cache_limit: usize,
    cache_scope: &'a str,
    cache_key: String,
    /// The `invalidate` calls before this read.
    generation: u64,
    activity_positions: Option<Arc<dyn PositionSource>>,
    tail_positions: Option<Arc<dyn PositionSource>>,
}

impl<'a> LogRead<'a> {
    fn new(reader: &'a RolloutReader, path: &'a LogPath, options: &RolloutOptions<'a>) -> Result<Self, Unreadable> {
        let RolloutOptions { initial_bytes, max_bytes, signal_cache_limit, cache_scope } = *options;
        let rollout_path = &*path.name;
        let state = reader.state();
        Ok(Self {
            reader,
            rollout_path,
            plain_file: path.file.as_deref().ok_or(Unreadable)?,
            initial_bytes,
            max_bytes,
            cache_limit: signal_cache_limit.min(THREAD_LIMIT),
            cache_scope,
            cache_key: format!("{rollout_path}\0{initial_bytes}\0{max_bytes}"),
            generation: state.generation,
            activity_positions: state.activity_positions.clone(),
            tail_positions: state.tail_positions.clone(),
        })
    }

    fn open(&self, log: &str) -> io::Result<LogFile> {
        LogFile::open(if log == self.rollout_path { self.plain_file } else { Path::new(log) })
    }

    fn counters(&self) -> &Counters {
        &self.reader.counters
    }

    fn signals(
        &self,
        can_reuse: Option<bool>,
        note: impl FnOnce(&str, StatSignature),
    ) -> Result<Arc<RolloutSignals>, Unreadable> {
        let cached = self.reader.state().signals.get(&self.cache_key, self.cache_scope, Some(self.cache_limit));
        let (log, signature) = match cached.as_ref().filter(|kept| !kept.invalidated) {
            Some(kept) if can_reuse.ok_or(Unreadable)? => (kept.entry.file.clone(), kept.entry.signature),
            _ => {
                self.mark_cached(true);
                log_file(self.rollout_path, self.plain_file)?
            }
        };
        note(&log, signature);
        if let Some(kept) = cached.as_ref().filter(|kept| kept.entry.signature == signature) {
            self.mark_cached(false);
            self.touch_activity();
            count(&self.counters().hits, 1);
            return Ok(kept.entry.signals.clone());
        }
        // With no result in memory, the saved result of an unchanged log is this result: no tail is read.
        let positions = self.tail_positions.as_deref().filter(|_| cached.is_none());
        if let Some((signals, guard)) = positions.and_then(|source| self.saved_tail(source, &log, &signature)) {
            if log == self.rollout_path {
                self.touch_activity();
            }
            count(&self.counters().hits, 1);
            return Ok(self.remember(log, signature, signals, Some(guard)));
        }
        count(&self.counters().misses, 1);
        if log == self.rollout_path {
            let (signals, guard) = self.read_plain(&signature)?;
            return Ok(self.remember(log, signature, signals, guard));
        }
        // A failure stays in memory until the file changes, but it has no saved position.
        let (signals, guard) =
            self.read_compressed(&log, signature.size as i64).unwrap_or_else(|Unreadable| (unreadable_signals(), None));
        Ok(self.remember(log, signature, signals, guard))
    }

    /// `false` only when no `invalidate` came during this read.
    fn mark_cached(&self, invalidated: bool) {
        let mut state = self.reader.state();
        let is_current = state.generation == self.generation;
        if let Some(kept) = state.signals.peek_mut(&self.cache_key).filter(|_| invalidated || is_current) {
            kept.invalidated = invalidated;
        }
    }

    /// This source keeps the scan state too.
    fn touch_activity(&self) {
        self.reader.state().activity.get(self.rollout_path, self.cache_scope, Some(self.cache_limit));
    }

    fn remember(
        &self,
        file: String,
        signature: StatSignature,
        signals: RolloutSignals,
        guard: Option<Vec<u8>>,
    ) -> Arc<RolloutSignals> {
        let signals = Arc::new(signals);
        let entry = Arc::new(SignalEntry {
            rollout_path: self.rollout_path.to_owned(),
            initial_bytes: self.initial_bytes,
            max_bytes: self.max_bytes,
            file,
            signature,
            signals: signals.clone(),
            saved: guard.filter(|_| self.tail_positions.is_some()).map(SavedGuard::new),
        });
        let mut state = self.reader.state();
        let kept = KeptSignals { entry, invalidated: state.generation != self.generation };
        state.signals.remember(&self.cache_key, kept, self.cache_scope, Some(self.cache_limit));
        signals
    }

    /// The saved signals of a log with no result in memory. The log must be the same file with the same size and times, the same tail limits,
    /// and the same last bytes.
    fn saved_tail(
        &self,
        source: &dyn PositionSource,
        log: &str,
        signature: &StatSignature,
    ) -> Option<(RolloutSignals, Vec<u8>)> {
        let record = SavedTail::take(source, self.rollout_path)?;
        let is_same = record.compressed == (log != self.rollout_path)
            && record.initial_bytes == self.initial_bytes as f64
            && record.max_bytes == self.max_bytes as f64
            && record.signature == *signature;
        if !is_same {
            return None;
        }
        let file = self.open(log).ok()?;
        let guard = file.read_guard(signature.size as i64, record.guard_bytes, &self.counters().bytes_read).ok()??;
        (source.digest(&guard) == record.guard_digest).then_some((record.signals, guard))
    }

    fn read_plain(&self, signature: &StatSignature) -> Result<(RolloutSignals, Option<Vec<u8>>), Unreadable> {
        let size = signature.size as u64;
        let mut bytes_to_read = self.initial_bytes.max(1).min(self.max_bytes).min(size);
        let mut parser = SignalParser::default();
        let mut tail_start = 0;
        let mut guard = None;
        let (mut signals, mut question_history_complete) = (RolloutSignals::default(), false);
        while bytes_to_read > 0 {
            let tail = read_tail(self.plain_file, bytes_to_read, size)?;
            tail_start = tail.start;
            guard = tail.guard;
            count(&self.counters().bytes_read, tail.bytes_read);
            tail.text.split('\n').try_for_each(|line| parser.line(line))?;
            question_history_complete = parser.question_history_complete;
            signals = std::mem::take(&mut parser).finish()?;
            let has_turn_boundary = [signals.latest_user_message_at_ms, signals.latest_agent_final_at_ms]
                .into_iter()
                .flatten()
                .any(|at_ms| at_ms != 0.0);
            if has_turn_boundary || bytes_to_read >= size || bytes_to_read >= self.max_bytes {
                break;
            }
            bytes_to_read = (bytes_to_read * 2).min(self.max_bytes).min(size);
        }
        // A human message or an abort clears all earlier questions. Otherwise keep the full history scan.
        // A stop without a window record in the tail needs the newest window record of the whole log.
        let lifecycle = &signals.lifecycle;
        let limit_before_tail =
            lifecycle.limit_window_at_ms == 0.0 && lifecycle.agent_running == Some(false) && lifecycle.limit_stopped;
        let turn_before_tail = lifecycle.agent_running.is_none();
        if tail_start > 0 && (limit_before_tail || turn_before_tail || !question_history_complete) {
            let activity = self.scan(signature, turn_before_tail || limit_before_tail)?;
            if turn_before_tail {
                signals.lifecycle = activity.lifecycle;
            } else if limit_before_tail {
                signals.lifecycle.limit_window_at_ms = activity.lifecycle.limit_window_at_ms;
                signals.lifecycle.limit_windows = activity.lifecycle.limit_windows;
            }
            signals.questions = activity.questions;
            signals.lifecycle.finalize(signals.latest_event_at_ms);
        }
        Ok((signals, guard))
    }

    /// A saved checkpoint for a log with no checkpoint in memory.
    fn saved_activity(&self, source: &dyn PositionSource, signature: &StatSignature) -> Option<ActivityEntry> {
        let record = SavedActivity::take(source, self.rollout_path)?;
        let (then, now) = (record.signature, signature);
        let is_same_file = then.dev == now.dev && then.ino == now.ino && now.size >= then.size;
        let is_unchanged = then.mtime_ms == now.mtime_ms && then.ctime_ms == now.ctime_ms;
        if !is_same_file || (now.size == then.size && !is_unchanged) {
            return None;
        }
        let file = LogFile::open(self.plain_file).ok()?;
        let guard =
            file.read_guard(then.size as i64, record.guard_bytes, &self.counters().lifecycle_bytes_read).ok()??;
        (source.digest(&guard) == record.guard_digest).then(|| ActivityEntry {
            signature: then,
            offset: record.offset,
            lifecycle: record.lifecycle,
            questions: record.questions,
            full: record.full,
            saved: Some(SavedGuard::new(guard)),
        })
    }

    fn remember_activity(&self, entry: ActivityEntry) -> Arc<ActivityEntry> {
        let entry = Arc::new(entry);
        let mut state = self.reader.state();
        state.activity.remember(self.rollout_path, entry.clone(), self.cache_scope, Some(self.cache_limit));
        entry
    }

    /// The questions of the whole log, and its lifecycle with `need_lifecycle`. The scan goes on where the last one stopped.
    fn scan(&self, signature: &StatSignature, need_lifecycle: bool) -> Result<Activity, Unreadable> {
        let kept = self.reader.state().activity.get(self.rollout_path, self.cache_scope, Some(self.cache_limit));
        // A seed that is not read again stays in memory, so the next save keeps it.
        let kept = kept.or_else(|| {
            let source = self.activity_positions.as_deref()?;
            Some(self.remember_activity(self.saved_activity(source, signature)?))
        });
        let kept = kept.filter(|kept| {
            let (then, now) = (&kept.signature, signature);
            let is_unchanged = then.mtime_ms == now.mtime_ms && then.ctime_ms == now.ctime_ms;
            (kept.full || !need_lifecycle)
                && then.ino == now.ino
                && then.dev == now.dev
                && (now.size > then.size || (now.size == then.size && is_unchanged))
        });
        let full = need_lifecycle || kept.as_ref().is_some_and(|kept| kept.full);
        let size = signature.size as i64;
        let (start, mut scan) = match kept {
            Some(kept) => (kept.offset, Scan { lifecycle: kept.lifecycle.clone(), questions: kept.questions.clone() }),
            None => (0, Scan { lifecycle: Lifecycle::default(), questions: Questions::default() }),
        };
        if start == size {
            return Activity::new(scan.lifecycle, &scan.questions);
        }
        let file = LogFile::open(self.plain_file)?;
        // The last line without a newline is applied now and read again after the next append.
        let last_line = self.scan_lines(&file, start, size, full, &mut scan)?;
        let guard = match self.activity_positions {
            Some(_) => file.read_guard(size, guard_bytes_of(size), &self.counters().lifecycle_bytes_read)?,
            None => None,
        };
        scan.apply_line(&last_line)?;
        // The baseline keeps the scan state also when it then throws for the questions.
        let activity = Activity::new(scan.lifecycle.clone(), &scan.questions);
        self.remember_activity(ActivityEntry {
            signature: *signature,
            offset: size - unfinished_bytes(&last_line),
            lifecycle: scan.lifecycle,
            questions: scan.questions,
            full,
            saved: guard.map(SavedGuard::new),
        });
        activity
    }

    /// Applies the lines from `start` to `size`, and gives the last one when it has no newline.
    fn scan_lines(
        &self,
        file: &LogFile,
        start: i64,
        size: i64,
        full: bool,
        scan: &mut Scan,
    ) -> Result<Vec<u8>, Unreadable> {
        let mut buffer = vec![0; SCAN_CHUNK_BYTES.min(size - start + SCAN_OVERLAP_BYTES as i64) as usize];
        let mut partial = Vec::new();
        let mut position = start;
        while position < size {
            // Only a real question call changes an empty question map, so the bytes before the next call need no line parsing.
            if !full && scan.questions.is_empty() && partial.is_empty() {
                position = self.find_question_call_line(file, &mut buffer, position, size)?;
            }
            let length = buffer.len().min((size - position) as usize);
            let bytes_read = file.read_at(&mut buffer[..length], position)?;
            if bytes_read == 0 {
                break;
            }
            count(&self.counters().lifecycle_bytes_read, bytes_read);
            let chunk = &buffer[..bytes_read];
            let mut from = 0;
            loop {
                let Some(newline) = newline_in(&chunk[from..]).map(|index| from + index) else {
                    partial.extend_from_slice(&chunk[from..]);
                    // Such a line is no text of Node.js, also with 3 bytes for each unit: do not keep more of it in memory.
                    if partial.len() > 3 * MAX_TEXT_LENGTH {
                        return Err(Unreadable);
                    }
                    from = bytes_read;
                    break;
                };
                if partial.is_empty() {
                    scan.apply_line(&chunk[from..newline])?;
                } else {
                    partial.extend_from_slice(&chunk[from..newline]);
                    scan.apply_line(&partial)?;
                    partial.clear();
                }
                from = newline + 1;
                if from >= bytes_read || (!full && scan.questions.is_empty()) {
                    break;
                }
            }
            position += from as i64;
        }
        Ok(partial)
    }

    /// Where line processing must resume: the start of the line with the next question call, else of an unfinished last line, else `size`.
    fn find_question_call_line(&self, file: &LogFile, buffer: &mut [u8], start: i64, size: i64) -> io::Result<i64> {
        let mut line_start = start;
        let mut keep = 0;
        let mut position = start;
        while position < size {
            let end = buffer.len().min(keep + (size - position) as usize);
            let bytes_read = file.read_at(&mut buffer[keep..end], position)?;
            if bytes_read == 0 {
                break;
            }
            count(&self.counters().lifecycle_bytes_read, bytes_read);
            let chunk = &buffer[..keep + bytes_read];
            let base = position - keep as i64;
            let line_after = |newline: Option<usize>, line_start: i64| {
                newline.map_or(line_start, |newline| line_start.max(base + newline as i64 + 1))
            };
            if let Some(hit) = question_call_in(chunk, (keep + 1).saturating_sub(QUESTION_CALL_NEEDLE.len())) {
                return Ok(line_after(last_newline_in(&chunk[..hit]), line_start));
            }
            line_start = line_after(last_newline_in(chunk), line_start);
            position += bytes_read as i64;
            let length = chunk.len();
            keep = length.min(SCAN_OVERLAP_BYTES);
            buffer.copy_within(length - keep..length, 0);
        }
        Ok(line_start)
    }

    /// The signals of a whole compressed log (Codex 0.169 compresses a log after 7 days with no use). A zstd stream cannot seek, so there is no
    /// tail read. The compressed bytes do provide the guard of a saved whole-log result.
    fn read_compressed(&self, log: &str, size: i64) -> Result<(RolloutSignals, Option<Vec<u8>>), Unreadable> {
        count(&self.counters().decompressions, 1);
        let mut lines = StreamLines::default();
        // The `end` of the baseline stream is inclusive, so it reads one byte more than the size when a file grows.
        let mut input = File::open(log)?.take(size as u64 + 1);
        let mut decoder = Decoder::new()?;
        let mut block = vec![0; STREAM_READ_BYTES];
        let mut output = vec![0; STREAM_OUTPUT_BYTES];
        let mut output_length = 0;
        // The bytes that the open frame still needs; 0 is the end of a frame. An empty file has no frame.
        let mut missing = 1;
        let mut ended = false;
        // The decoder calls for the block with the end of the frame.
        let mut steps = 0;
        loop {
            let block_length = input.read(&mut block)?;
            if block_length == 0 {
                break;
            }
            count(&self.counters().bytes_read, block_length);
            // The stream of Node.js ends when a frame ends inside a read block: the rest of this block is ignored. It still decodes the later
            // blocks, and only an error or more output there makes the log unreadable.
            if ended {
                // It closes too early (`Premature close`) when it knows the end of the file before its reader has the last output. A short next
                // block needs 2 file reads for that, at the same time as the steps: with 2 steps the baseline gives one result or the other.
                let closes_early = steps > 2 && block_length < STREAM_READ_BYTES;
                if closes_early || decoder.run_on_buffers(&block[..block_length], &mut output)?.bytes_written > 0 {
                    return Err(Unreadable);
                }
                steps = 0;
                continue;
            }
            steps = 0;
            let mut rest = &block[..block_length];
            loop {
                steps += 1;
                let step = decoder.run_on_buffers(rest, &mut output[output_length..])?;
                lines.push(&output[output_length..output_length + step.bytes_written])?;
                output_length += step.bytes_written;
                rest = &rest[step.bytes_read..];
                missing = step.remaining;
                if output_length < output.len() {
                    ended = !rest.is_empty();
                    break;
                }
                output_length = 0;
                // The frame ended with the full output, and there is no input for the next one.
                if missing == 0 && rest.is_empty() {
                    break;
                }
            }
        }
        if missing != 0 && !ended {
            return Err(Unreadable);
        }
        lines.end_line()?;
        let signals = lines.parser.finish()?;
        let guard = match self.tail_positions {
            Some(_) => LogFile::open(log)?.read_guard(size, guard_bytes_of(size), &self.counters().bytes_read)?,
            None => None,
        };
        Ok((signals, guard))
    }
}
