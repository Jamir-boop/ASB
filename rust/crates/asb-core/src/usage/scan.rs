//! The usage of each transcript file, and its cache on disk (port of `src/usage-scan-cache.mjs`).
//!
//! Ported from T3 Code (<https://github.com/pingdotgg/t3code>), apps/server/src/usage/usageScanCache.ts, commit 3cb16cf. MIT License,
//! Copyright (c) 2026 T3 Tools Inc. See THIRD_PARTY_NOTICES.md.
//! ASB keeps the per-file cache by size and change time, and a refresh that reads only the new bytes of a grown file.
//! The file on disk is private: keys are SHA-256 digests of the paths, and values are numbers, model names, the reader state, and digests of
//! the record IDs (Claude message and request IDs, Grok session and prompt IDs, Pi entry IDs). No path, title, folder name, or message text.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use std::{mem, thread};

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use regex::bytes::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::format_claude::parse_claude_line;
use super::format_codex::{CodexScanState, parse_codex_line};
use super::format_grok::parse_grok_line;
use super::format_pi::{PiScanState, parse_pi_line};
use super::pricing::round;
use super::{Tokens, UsageRecord};
use crate::data_cache::StatSignature;
use crate::js;
use crate::runtime_text::{buffer_text, read_range};

mod cache;
mod json_items;

pub use cache::*;

pub const GUARD_LENGTH: usize = 64;
pub const QUARTER_HOUR_MS: f64 = 15.0 * 60.0 * 1000.0;
const CHUNK_BYTES: usize = 1024 * 1024;
const YIELD_AFTER_MS: f64 = 25.0;
/// The usage scan rests 3 times the CPU time of its work, so it uses at most about a third of one core; one rest is at most `MAX_REST_MS`.
pub const SCAN_REST_RATIO: f64 = 3.0;
pub const MAX_REST_MS: f64 = 200.0;

/// The apps that write their usage to transcript files, in the order of the cache file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileApp {
    Codex,
    Claude,
    Grok,
    Pi,
}

impl FileApp {
    pub const ALL: [Self; 4] = [Self::Codex, Self::Claude, Self::Grok, Self::Pi];

    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Grok => "grok",
            Self::Pi => "pi",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|app| app.name() == name)
    }

    /// A format with a new version drops its old entries, so only its files are read again.
    /// Pi 2: summaries take a model and calls take tier tags.
    fn cache_version(self) -> i64 {
        if self == Self::Pi { 2 } else { 1 }
    }

    /// Only lines with a marker are parsed.
    fn markers(self) -> &'static Regex {
        // Metadata lines of Codex carry the model and the fork state even without usage.
        static CODEX: LazyLock<Regex> = LazyLock::new(|| marker(r#""token_count"|"turn_context"|"session_meta""#));
        static USAGE: LazyLock<Regex> = LazyLock::new(|| marker(r#""usage""#));
        static GROK: LazyLock<Regex> = LazyLock::new(|| marker(r#""turn_completed""#));
        match self {
            Self::Codex => &CODEX,
            Self::Claude | Self::Pi => &USAGE,
            Self::Grok => &GROK,
        }
    }

    fn initial_state(self) -> ReaderState {
        match self {
            Self::Codex => ReaderState::Codex(CodexScanState::default()),
            Self::Claude | Self::Grok => ReaderState::None,
            Self::Pi => ReaderState::Pi(PiScanState::default()),
        }
    }

    fn state_from_value(self, state: &Value) -> Option<ReaderState> {
        match self {
            Self::Codex => CodexScanState::from_value(state).map(ReaderState::Codex),
            Self::Claude | Self::Grok => state.is_null().then_some(ReaderState::None),
            Self::Pi => PiScanState::from_value(state).map(ReaderState::Pi),
        }
    }
}

fn marker(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

/// What a reader carries from line to line.
#[derive(Clone, Debug, PartialEq)]
pub enum ReaderState {
    /// Claude and Grok.
    None,
    Codex(CodexScanState),
    Pi(PiScanState),
}

impl ReaderState {
    fn to_value(&self) -> Value {
        match self {
            Self::None => Value::Null,
            Self::Codex(state) => state.to_value(),
            Self::Pi(state) => state.to_value(),
        }
    }
}

/// The tokens of a model in a quarter hour. Parts with no key in the same quarter hour and model are one record, so a Codex rollout keeps a few
/// records.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanRecord {
    /// The number of quarter hours since 1970.
    pub quarter: f64,
    pub model: Arc<str>,
    pub tokens: Tokens,
    /// A digest of the record ID.
    pub key: Option<Arc<str>>,
}

/// The bytes before the offset of an entry: the file is resumed only when they did not change.
#[derive(Clone, Debug, PartialEq)]
pub struct TailGuard {
    pub length: usize,
    pub hash: String,
}

/// The usage of one transcript file up to `offset`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanEntry {
    pub app: FileApp,
    pub size: f64,
    pub mtime_ms: f64,
    pub offset: u64,
    pub guard_length: usize,
    pub guard_hash: String,
    /// `None` for a compressed file and for an entry of an older ASB.
    pub tail: Option<TailGuard>,
    pub state: ReaderState,
    pub records: Vec<ScanRecord>,
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The key of a transcript in the cache.
pub fn path_key(file: &str) -> String {
    hex_digest(file.as_bytes())
}

fn guard_hash(bytes: &[u8]) -> String {
    let mut hash = hex_digest(bytes);
    hash.truncate(32);
    hash
}

fn key_digest(dedupe_key: &str) -> Arc<str> {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(dedupe_key))[..22].into()
}

/// The clock, the CPU time of the process, and the wait of a `Yielder`, all in milliseconds.
pub struct YieldTimers<'a> {
    pub now_ms: Box<dyn Fn() -> f64 + 'a>,
    pub cpu_ms: Box<dyn Fn() -> f64 + 'a>,
    pub sleep_ms: Box<dyn Fn(f64) + 'a>,
}

impl Default for YieldTimers<'_> {
    fn default() -> Self {
        Self {
            now_ms: Box::new(|| js::now_ms() as f64),
            cpu_ms: Box::new(process_cpu_ms),
            sleep_ms: Box::new(|ms| thread::sleep(Duration::from_secs_f64(ms / 1000.0))),
        }
    }
}

/// Leaves the CPU to other apps after at least each `YIELD_AFTER_MS` of work: a wait of `rest_ratio` times the CPU time of the process since
/// the last wait, at most `MAX_REST_MS`. The CPU time counts all threads. With a `rest_ratio` of 0 there is no wait: the engine runs a scan
/// on a thread of its own, so its event loop needs no turn.
pub struct Yielder<'a> {
    timers: YieldTimers<'a>,
    rest_ratio: f64,
    last_ms: f64,
    last_cpu_ms: f64,
}

impl<'a> Yielder<'a> {
    pub fn new(rest_ratio: f64, timers: YieldTimers<'a>) -> Self {
        let (last_ms, last_cpu_ms) = ((timers.now_ms)(), (timers.cpu_ms)());
        Self { timers, rest_ratio, last_ms, last_cpu_ms }
    }

    pub fn pause(&mut self) {
        if (self.timers.now_ms)() - self.last_ms < YIELD_AFTER_MS {
            return;
        }
        let rest_ms = round(((self.timers.cpu_ms)() - self.last_cpu_ms) * self.rest_ratio).min(MAX_REST_MS);
        if rest_ms > 0.0 {
            (self.timers.sleep_ms)(rest_ms);
        }
        self.last_ms = (self.timers.now_ms)();
        self.last_cpu_ms = (self.timers.cpu_ms)();
    }
}

/// The CPU time of all threads of this process.
#[cfg(unix)]
#[allow(unsafe_code)]
fn process_cpu_ms() -> f64 {
    // No used crate has a safe form of this C call. It takes nothing, and on all POSIX systems it counts microseconds.
    unsafe extern "C" {
        safe fn clock() -> std::ffi::c_long;
    }
    clock() as f64 / 1000.0
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn process_cpu_ms() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // The handle of the own process needs no close, and the four places live during the call. An error leaves them 0.
    unsafe {
        GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user);
    }
    // Units of 100 nanoseconds.
    let ms =
        |time: FILETIME| (f64::from(time.dwHighDateTime) * 4_294_967_296.0 + f64::from(time.dwLowDateTime)) / 10_000.0;
    ms(times[2]) + ms(times[3])
}

/// The records of a file that grow with each line.
struct Reader {
    app: FileApp,
    tiers_from_ms: Option<f64>,
    state: ReaderState,
    records: Vec<ScanRecord>,
    /// The index of the record of each key.
    seen: HashMap<Arc<str>, usize>,
}

impl Reader {
    fn new(app: FileApp, tiers_from_ms: Option<f64>, state: ReaderState, records: Vec<ScanRecord>) -> Self {
        let key_of = |(index, record): (usize, &ScanRecord)| {
            record.key.clone().filter(|key| !key.is_empty()).map(|key| (key, index))
        };
        let seen = records.iter().enumerate().filter_map(key_of).collect();
        Self { app, tiers_from_ms, state, records, seen }
    }

    /// A repeated key keeps its first quarter hour and model and the larger counts: early lines of a streamed reply count less output.
    fn add_record(&mut self, record: UsageRecord) {
        let quarter = (record.timestamp_ms / QUARTER_HOUR_MS).floor();
        let key = record.dedupe_key.as_deref().map(key_digest);
        if let Some(index) = key.as_ref().and_then(|key| self.seen.get(key)) {
            let kept = &mut self.records[*index];
            kept.tokens = kept.tokens.zip(record.tokens, f64::max);
            return;
        }
        let last = self.records.last_mut().filter(|last| *last.model == *record.model);
        let model = match last {
            Some(last) if key.is_none() && last.key.is_none() && last.quarter == quarter => {
                last.tokens.add(record.tokens);
                return;
            }
            Some(last) => last.model.clone(),
            None => record.model.into(),
        };
        if let Some(key) = &key {
            self.seen.insert(key.clone(), self.records.len());
        }
        self.records.push(ScanRecord { quarter, model, tokens: record.tokens, key });
    }

    /// Reads complete lines in file order, because the Codex reader state depends on the order. A line above the text limit is an error.
    fn read_lines(&mut self, data: &[u8]) -> io::Result<()> {
        let mut at = 0;
        while let Some(found) = self.app.markers().find_at(data, at) {
            let start = data[..found.start()].iter().rposition(|byte| *byte == b'\n').map_or(0, |newline| newline + 1);
            let end =
                data[found.end()..].iter().position(|byte| *byte == b'\n').map_or(data.len(), |at| found.end() + at);
            self.read_line(&buffer_text(&data[start..end])?);
            at = end;
        }
        Ok(())
    }

    fn read_line(&mut self, line: &str) {
        match (self.app, &mut self.state) {
            (FileApp::Claude, _) => {
                for record in parse_claude_line(line, self.tiers_from_ms) {
                    self.add_record(record);
                }
            }
            (_, ReaderState::Codex(state)) => {
                if let Some(record) = parse_codex_line(line, state, self.tiers_from_ms) {
                    self.add_record(record);
                }
            }
            (_, ReaderState::Pi(state)) => {
                if let Some(record) = parse_pi_line(line, state) {
                    self.add_record(record);
                }
            }
            (_, ReaderState::None) => {
                for record in parse_grok_line(line) {
                    self.add_record(record);
                }
            }
        }
    }
}

fn read_exactly(handle: &File, length: usize, position: u64, bytes_read: &mut u64) -> io::Result<Vec<u8>> {
    let buffer = read_range(handle, position, length as u64)?;
    *bytes_read += buffer.len() as u64;
    Ok(buffer)
}

/// The bytes after the last complete line.
#[derive(Default)]
struct Pending(Vec<u8>);

impl Pending {
    /// Adds a chunk. When it ends a line, `read` gets all complete lines.
    fn push(&mut self, chunk: &[u8], read: impl FnOnce(&[u8]) -> io::Result<()>) -> io::Result<()> {
        let Some(newline) = chunk.iter().rposition(|byte| *byte == b'\n') else {
            self.0.extend_from_slice(chunk);
            return Ok(());
        };
        let (lines, rest) = chunk.split_at(newline + 1);
        if self.0.is_empty() {
            read(lines)?;
        } else {
            self.0.extend_from_slice(lines);
            read(&mem::take(&mut self.0))?;
        }
        self.0.extend_from_slice(rest);
        Ok(())
    }
}

/// A compressed file is never resumed, so it has no tail guard.
fn scan_compressed(
    handle: &File,
    info: &StatSignature,
    mut reader: Reader,
    bytes_read: &mut u64,
    pause: &mut dyn FnMut(),
) -> io::Result<ScanEntry> {
    struct Counted<'a>(&'a File, &'a mut u64);
    impl Read for Counted<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = self.0.read(buffer)?;
            *self.1 += count as u64;
            Ok(count)
        }
    }
    // As in Node.js, only the first frame counts, and the bytes after it are ignored.
    let mut stream = zstd::Decoder::new(Counted(handle, bytes_read))?.single_frame();
    let mut pending = Pending::default();
    let mut chunk = Vec::with_capacity(CHUNK_BYTES);
    loop {
        chunk.clear();
        stream.by_ref().take(CHUNK_BYTES as u64).read_to_end(&mut chunk)?;
        if chunk.is_empty() {
            break;
        }
        pending.push(&chunk, |lines| reader.read_lines(lines))?;
        pause();
    }
    drop(stream);
    reader.read_lines(&pending.0)?;
    let guard_length = GUARD_LENGTH.min(info.size as usize);
    Ok(ScanEntry {
        app: reader.app,
        size: info.size,
        mtime_ms: info.mtime_ms,
        offset: info.size as u64,
        guard_length,
        guard_hash: guard_hash(&read_exactly(handle, guard_length, 0, bytes_read)?),
        tail: None,
        state: reader.state,
        records: reader.records,
    })
}

/// The bytes before the offset of the entry, when the file can be read from there: its first bytes and the bytes of the tail guard, which ends
/// with a newline, did not change.
fn resume_tail(
    handle: &File,
    info: &StatSignature,
    entry: &ScanEntry,
    bytes_read: &mut u64,
) -> io::Result<Option<Vec<u8>>> {
    let tail = entry.tail.as_ref().filter(|tail| tail.length as u64 == entry.offset.min(GUARD_LENGTH as u64));
    if entry.offset as f64 > info.size
        || entry.guard_length as u64 > entry.offset
        || (entry.offset > 0 && tail.is_none())
        || guard_hash(&read_exactly(handle, entry.guard_length, 0, bytes_read)?) != entry.guard_hash
    {
        return Ok(None);
    }
    let Some(tail) = tail.filter(|_| entry.offset > 0) else { return Ok(Some(Vec::new())) };
    let bytes = read_exactly(handle, tail.length, entry.offset - tail.length as u64, bytes_read)?;
    Ok((bytes.last() == Some(&b'\n') && guard_hash(&bytes) == tail.hash).then_some(bytes))
}

/// Reads the usage of one transcript. An unchanged file gives the old entry (the same `Arc`) with no read. A grown file whose first bytes and
/// the last bytes before its offset (the tail guard, which ends with a newline) did not change is read from its offset; a shorter file, or one
/// whose guards changed or that has no tail guard yet, is read again from 0.
/// Live files need a newline for their last line; compressed files also count their last line at end of stream.
/// Codex and Claude records at or after `tiers_from_ms` get tier tags in their model names (no tags without it).
pub fn scan_file(
    file: &str,
    info: &StatSignature,
    previous: Option<&Arc<ScanEntry>>,
    app: FileApp,
    tiers_from_ms: Option<f64>,
    bytes_read: &mut u64,
    pause: &mut dyn FnMut(),
) -> io::Result<Arc<ScanEntry>> {
    let previous = previous.filter(|entry| entry.app == app);
    if let Some(entry) = previous.filter(|entry| entry.size == info.size && entry.mtime_ms == info.mtime_ms) {
        return Ok(entry.clone());
    }
    let handle = File::open(file)?;
    if file.ends_with(".zst") {
        let reader = Reader::new(app, tiers_from_ms, app.initial_state(), Vec::new());
        return scan_compressed(&handle, info, reader, bytes_read, pause).map(Arc::new);
    }
    let resumed = match previous {
        Some(entry) => resume_tail(&handle, info, entry, bytes_read)?.map(|tail| (entry, tail)),
        None => None,
    };
    let (mut offset, mut guard, mut tail, mut reader) = match resumed {
        Some((entry, tail)) => (
            entry.offset,
            (entry.guard_length, entry.guard_hash.clone()),
            tail,
            Reader::new(app, tiers_from_ms, entry.state.clone(), entry.records.clone()),
        ),
        None => (0, (0, guard_hash(&[])), Vec::new(), Reader::new(app, tiers_from_ms, app.initial_state(), Vec::new())),
    };
    let size = info.size as u64;
    let mut pending = Pending::default();
    let mut position = offset;
    while position < size {
        let length = (CHUNK_BYTES as u64).min(size - position) as usize;
        let chunk = read_exactly(&handle, length, position, bytes_read)?;
        if chunk.is_empty() {
            break;
        }
        position += chunk.len() as u64;
        pending.push(&chunk, |lines| {
            reader.read_lines(lines)?;
            offset += lines.len() as u64;
            tail.extend_from_slice(&lines[lines.len().saturating_sub(GUARD_LENGTH)..]);
            tail.drain(..tail.len().saturating_sub(GUARD_LENGTH));
            pause();
            Ok(())
        })?;
    }
    let guard_length = offset.min(GUARD_LENGTH as u64) as usize;
    if guard_length != guard.0 {
        guard = (guard_length, guard_hash(&read_exactly(&handle, guard_length, 0, bytes_read)?));
    }
    Ok(Arc::new(ScanEntry {
        app,
        size: info.size,
        mtime_ms: info.mtime_ms,
        offset,
        guard_length: guard.0,
        guard_hash: guard.1,
        tail: Some(TailGuard { length: tail.len(), hash: guard_hash(&tail) }),
        state: reader.state,
        records: reader.records,
    }))
}
