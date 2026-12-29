//! The reads of the transcripts, with their cache: the tail of a file, the append after the last read, and the scan of a whole file for its
//! lifecycle.

use std::collections::HashMap;
use std::error::Error;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::index::ClaudeFiles;
use super::lifecycle::{Lifecycle, MAX_ENTRIES};
use super::question::{QuestionText, is_claude_question_tool};
use super::signals::{SignalState, Signals};
use super::{is_inside, lock, positions};
use crate::data_cache::{SourceCache, StatSignature};
use crate::js::{self, NoPrimitive};
use crate::positions_api::PositionSource;
use crate::reader::FileScan;
use crate::runtime_text::{read_range, uninterrupted};
use crate::text::Utf8Decoder;

/// The bytes before a read position that must be the same at an append.
pub(super) const APPEND_GUARD_BYTES: usize = 64;
const SCAN_CHUNK_BYTES: usize = 64 * 1024;
/// The longest text of Node.js. A longer line makes the transcript unreadable; the baseline ends with an uncaught error then.
const MAX_LINE_BYTES: usize = 0x1fff_ffe8;

/// How a loader reads its transcripts.
#[derive(Clone, Copy)]
pub struct ReadOptions<'a> {
    /// The tail limit.
    pub max_bytes: u64,
    pub cache_scope: &'a str,
    pub scan: &'a FileScan,
    pub now_ms: f64,
    /// The start of the live process of the session, or `None` with no live record.
    pub live_started_at_ms: Option<f64>,
}

/// The end of a file as text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TailText {
    pub text: String,
    /// The byte after the last line feed.
    pub offset: u64,
    pub guard: Vec<u8>,
}

/// The result of one read. It does not change after this: an append works on a copy of `state`, so a save of the positions never sees a
/// state that a running read changes.
pub(super) struct TranscriptRead {
    pub state: SignalState,
    pub signals: Signals,
    /// The byte after the last complete line, which `state` has.
    pub offset: u64,
    /// The last bytes of the read.
    pub guard: Vec<u8>,
    /// The result is the one of a new engine for this file: only such a result can be saved.
    pub is_tail_result: bool,
    /// The result came from a saved tail record.
    pub is_restored_tail: bool,
}

pub(super) struct CachedRead {
    pub signature: StatSignature,
    pub state: SignalState,
    pub signals: Arc<Signals>,
    pub offset: u64,
    pub guard: Vec<u8>,
    pub is_tail_result: bool,
    pub is_restored_tail: bool,
    /// The time of the read, while positions are saved.
    pub at_ms: Option<f64>,
    is_invalidated: AtomicBool,
}

/// A read that runs now. Two loads that need the same file share it.
#[derive(Default)]
struct RunningRead {
    signals: OnceLock<Arc<Signals>>,
    /// The file changed during the read, so the next load reads it again.
    is_invalidated: AtomicBool,
}

/// The start of a lifecycle scan that goes on from an earlier read.
pub(super) struct LifecycleSeed {
    pub lifecycle: Arc<Lifecycle>,
    pub offset: u64,
    pub guard_before: Vec<u8>,
}

/// The saved results of the last engine. Only the engine sets them; without them the reader keeps all state in memory.
#[derive(Default)]
pub(super) struct Positions {
    pub lifecycle: Option<Arc<dyn PositionSource>>,
    pub tail: Option<Arc<dyn PositionSource>>,
}

pub(super) struct Transcripts {
    pub questions: QuestionText,
    pub positions: Mutex<Positions>,
    /// By path, a NUL, and the tail limit.
    cache: Mutex<SourceCache<Arc<CachedRead>>>,
    running: Mutex<HashMap<String, Arc<RunningRead>>>,
    hits: AtomicU64,
    misses: AtomicU64,
    bytes_read: AtomicU64,
}

type ReadResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

impl Default for Transcripts {
    fn default() -> Self {
        Self {
            questions: QuestionText::default(),
            positions: Mutex::default(),
            cache: Mutex::new(SourceCache::new(MAX_ENTRIES)),
            running: Mutex::default(),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            bytes_read: AtomicU64::new(0),
        }
    }
}

impl Transcripts {
    /// The hits, the misses, and the bytes of the tails, scans, and guards.
    pub fn counts(&self) -> (u64, u64, u64) {
        let count = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        (count(&self.hits), count(&self.misses), count(&self.bytes_read))
    }

    fn count_bytes(&self, bytes: usize) {
        self.bytes_read.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Each cached read with its path and tail limit.
    pub fn cached_reads(&self) -> Vec<(String, u64, Arc<CachedRead>)> {
        let split = |key: &str| {
            let (file_path, max_bytes) = key.rsplit_once('\0')?;
            Some((file_path.to_owned(), max_bytes.parse().ok()?))
        };
        let cache = lock(&self.cache);
        cache.iter().filter_map(|(key, read)| split(key).map(|(path, max)| (path, max, read.clone()))).collect()
    }

    /// The phone text switch. A change drops the cached reads of transcripts with a pending question, so the next read keeps the question
    /// text (on) or no text (off). Returns true when the value changed.
    pub fn use_question_text(&self, is_on: bool) -> bool {
        if !self.questions.set(is_on) {
            return false;
        }
        let mut cache = lock(&self.cache);
        // A wrap-up question is a pending AskUserQuestion too, so this drops its read with the others.
        let has_question = |read: &CachedRead| {
            read.state.has_question()
                || read.signals.pending_tools.iter().any(|tool| is_claude_question_tool(&tool.tool))
        };
        let dropped: Vec<String> =
            cache.iter().filter(|(_, read)| has_question(read)).map(|(key, _)| key.clone()).collect();
        for key in dropped {
            cache.delete(&key);
        }
        true
    }

    /// A changed file or folder: its reads are done again at the next load.
    pub fn invalidate(&self, file_path: &str) {
        let is_changed = |key: &str| key.rsplit_once('\0').is_some_and(|(path, _)| is_inside(path, file_path));
        for (key, read) in lock(&self.running).iter() {
            if is_changed(key) {
                read.is_invalidated.store(true, Ordering::SeqCst);
            }
        }
        for (key, read) in lock(&self.cache).iter() {
            if is_changed(key) {
                read.is_invalidated.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn retain_scopes(&self, scopes: impl IntoIterator<Item = String>) {
        lock(&self.cache).retain_scopes(scopes);
    }

    /// The signals of a transcript. A file that cannot be read has the empty ones.
    pub fn read(&self, files: &ClaudeFiles, file_path: &str, options: &ReadOptions) -> Arc<Signals> {
        let key = format!("{file_path}\0{}", options.max_bytes);
        let (read, is_shared) = {
            let mut running = lock(&self.running);
            match running.get(&key).filter(|read| !read.is_invalidated.load(Ordering::SeqCst)) {
                Some(read) => (read.clone(), true),
                None => {
                    let read = Arc::<RunningRead>::default();
                    running.insert(key.clone(), read.clone());
                    (read, false)
                }
            }
        };
        let signals = read
            .signals
            .get_or_init(|| self.read_file(files, file_path, &key, options, &read.is_invalidated).unwrap_or_default())
            .clone();
        if is_shared {
            lock(&self.cache).get(&key, options.cache_scope, None);
            self.hits.fetch_add(1, Ordering::Relaxed);
        } else {
            let mut running = lock(&self.running);
            if running.get(&key).is_some_and(|current| Arc::ptr_eq(current, &read)) {
                running.remove(&key);
            }
        }
        signals
    }

    fn read_file(
        &self,
        files: &ClaudeFiles,
        file_path: &str,
        key: &str,
        options: &ReadOptions,
        is_invalidated: &AtomicBool,
    ) -> ReadResult<Arc<Signals>> {
        let generation = self.questions.generation();
        // The cached file index does not refresh transcript stats, so each read gets a current one.
        let signature = files.stat(file_path, options.scan, options.cache_scope)?;
        let cached = lock(&self.cache).get(key, options.cache_scope, None);
        if let Some(cached) = &cached
            && !cached.is_invalidated.load(Ordering::SeqCst)
            && cached.signature == signature
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(cached.signals.clone());
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let (lifecycle_positions, tail_positions) = {
            let positions = lock(&self.positions);
            (positions.lifecycle.clone(), positions.tail.clone())
        };
        let is_saved = lifecycle_positions.is_some() || tail_positions.is_some();

        let read = match cached {
            Some(cached) => match self.read_append(file_path, signature, &cached)? {
                Append::Read(read) => *read,
                Append::Seed(seed) => self.read_tail(file_path, signature, options.max_bytes, || seed)?,
            },
            None => {
                // A saved tail gives the result of the full read of an unchanged transcript: only the guard bytes are read.
                let saved = tail_positions.and_then(|tail_positions| {
                    self.saved_tail(
                        file_path,
                        signature,
                        options.max_bytes,
                        &*tail_positions,
                        lifecycle_positions.as_deref(),
                    )
                });
                // With no state in memory, a saved position that agrees with the file starts the lifecycle scan at its offset.
                let seed = || self.saved_lifecycle(file_path, signature, lifecycle_positions.as_deref()?);
                match saved {
                    Some(saved) => saved,
                    None => self.read_tail(file_path, signature, options.max_bytes, seed)?,
                }
            }
        };
        let signals = Arc::new(read.signals);
        let cached = Arc::new(CachedRead {
            signature,
            state: read.state,
            signals: signals.clone(),
            offset: read.offset,
            guard: read.guard,
            is_tail_result: read.is_tail_result,
            is_restored_tail: read.is_restored_tail,
            at_ms: is_saved.then(|| js::now_ms() as f64),
            is_invalidated: AtomicBool::new(false),
        });
        let mut cache = lock(&self.cache);
        if generation == self.questions.generation() {
            // A change during the read counts for the next load. `invalidate` marks the running read before it looks at the cache.
            cached.is_invalidated.store(is_invalidated.load(Ordering::SeqCst), Ordering::SeqCst);
            cache.remember(key, cached, options.cache_scope, None);
        }
        Ok(signals)
    }

    /// The new bytes of a file that only grew, if its bytes before the last end are the same.
    // shortcut: bytes before the guard stay unchanged on append; use full verification if writers edit earlier records.
    fn read_append(&self, file_path: &str, signature: StatSignature, cached: &CachedRead) -> ReadResult<Append> {
        let previous = cached.signature;
        if signature.size <= previous.size || signature.ino != previous.ino || signature.dev != previous.dev {
            return Ok(Append::Seed(None));
        }
        let guard = self.read_guard(file_path, previous.size as u64, cached.guard.len())?;
        if guard.as_ref() != Some(&cached.guard) {
            return Ok(Append::Seed(None));
        }
        let guard_before = guard_before(&cached.guard, previous.size as u64, cached.offset);
        if cached.is_restored_tail {
            let lifecycle = cached.state.fields.lifecycle.clone();
            return Ok(Append::Seed(Some(LifecycleSeed { lifecycle, offset: cached.offset, guard_before })));
        }
        // An append reads the lines after its offset, not the whole tail, so its result is not the tail result of a new engine: only a full
        // read of the tail is saved. Its result stays in memory, with the lifecycle checkpoint of the log.
        let size = signature.size as u64;
        let read = self.scan(file_path, size, cached.state.clone(), cached.offset, guard_before, false)?;
        Ok(Append::Read(Box::new(read)))
    }

    /// The result of the last `max_bytes` bytes. A larger file gets its lifecycle from a scan of the whole file, or from the end of `seed`.
    fn read_tail(
        &self,
        file_path: &str,
        signature: StatSignature,
        max_bytes: u64,
        seed: impl FnOnce() -> Option<LifecycleSeed>,
    ) -> ReadResult<TranscriptRead> {
        let size = signature.size as u64;
        let tail = self.read_tail_text(file_path, max_bytes, Some(size))?;
        let (complete, trailing) = tail.text.rsplit_once('\n').unwrap_or(("", &tail.text));
        let mut state = SignalState::default();
        complete.split('\n').try_for_each(|line| state.apply_line(line, false, &self.questions))?;
        let mut signals = if trailing.is_empty() {
            state.finish()
        } else {
            let mut visible = state.clone();
            visible.apply_line(trailing, false, &self.questions)?;
            visible.finish()
        };
        let TailText { mut offset, mut guard, .. } = tail;
        if size > max_bytes {
            let seed =
                seed().unwrap_or(LifecycleSeed { lifecycle: Arc::default(), offset: 0, guard_before: Vec::new() });
            let scan_state = SignalState::of_lifecycle(seed.lifecycle);
            let scan = self.scan(file_path, size, scan_state, seed.offset, seed.guard_before, true)?;
            state.fields.lifecycle = scan.state.fields.lifecycle;
            signals.lifecycle = scan.signals.lifecycle;
            (offset, guard) = (scan.offset, scan.guard);
        }
        Ok(TranscriptRead { state, signals, offset, guard, is_tail_result: true, is_restored_tail: false })
    }

    /// The last `max_bytes` bytes of a file of `size` bytes, without the line that the cut splits.
    pub fn read_tail_text(&self, file_path: &str, max_bytes: u64, size: Option<u64>) -> io::Result<TailText> {
        let file = File::open(file_path)?;
        let size = size.map_or_else(|| uninterrupted(|| file.metadata()).map(|info| info.len()), Ok)?;
        let start = size.saturating_sub(max_bytes);
        if size == start {
            return Ok(TailText::default());
        }
        let mut bytes = read_range(&file, start, size - start)?;
        self.count_bytes(bytes.len());
        let guard = bytes[bytes.len().saturating_sub(APPEND_GUARD_BYTES)..].to_vec();
        let offset = start + bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at as u64 + 1);
        if start > 0
            && let Some(first_line_end) = bytes.iter().position(|byte| *byte == b'\n')
        {
            bytes.drain(..=first_line_end);
        }
        let text =
            String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
        Ok(TailText { text, offset, guard })
    }

    /// The `length` bytes before `size`; `None` when the file is shorter.
    pub fn read_guard(&self, file_path: &str, size: u64, length: usize) -> io::Result<Option<Vec<u8>>> {
        if length == 0 {
            return Ok(Some(Vec::new()));
        }
        let guard = read_range(&File::open(file_path)?, size.saturating_sub(length as u64), length as u64)?;
        self.count_bytes(guard.len());
        Ok((guard.len() == length).then_some(guard))
    }

    /// Applies the lines from `start` to `size`. `guard` has the bytes before `start`.
    fn scan(
        &self,
        file_path: &str,
        size: u64,
        mut state: SignalState,
        start: u64,
        mut guard: Vec<u8>,
        lifecycle_only: bool,
    ) -> ReadResult<TranscriptRead> {
        let mut offset = start;
        let mut signals = None;
        if start != size {
            let mut file = File::open(file_path)?;
            file.seek(SeekFrom::Start(start))?;
            let mut input = file.take(size - start);
            let mut chunk = vec![0; SCAN_CHUNK_BYTES];
            let mut lines = Lines::default();
            let mut last_line = String::new();
            let mut position = start;
            loop {
                let length = input.read(&mut chunk)?;
                if length == 0 {
                    break;
                }
                let bytes = &chunk[..length];
                if let Some(last_newline) = bytes.iter().rposition(|byte| *byte == b'\n') {
                    offset = position + last_newline as u64 + 1;
                }
                position += length as u64;
                guard.extend_from_slice(&bytes[length.saturating_sub(APPEND_GUARD_BYTES)..]);
                guard.drain(..guard.len().saturating_sub(APPEND_GUARD_BYTES));
                lines.push(bytes, |line| {
                    let line = String::from_utf8_lossy(line).into_owned();
                    state.apply_line(&std::mem::replace(&mut last_line, line), lifecycle_only, &self.questions)
                })?;
            }
            if let Some(line) = lines.finish() {
                state.apply_line(&std::mem::replace(&mut last_line, line), lifecycle_only, &self.questions)?;
            }
            self.count_bytes((position - start) as usize);
            // A valid final record without a newline is visible, but it is not committed until its line is complete.
            if offset == size {
                state.apply_line(&last_line, lifecycle_only, &self.questions)?;
            } else {
                let mut visible = state.clone();
                visible.apply_line(&last_line, lifecycle_only, &self.questions)?;
                signals = Some(visible.finish());
            }
        }
        let signals = signals.unwrap_or_else(|| state.finish());
        Ok(TranscriptRead { state, signals, offset, guard, is_tail_result: false, is_restored_tail: false })
    }

    /// The saved tail result of an unchanged transcript. The file must be the same file with the same size and times, the same tail limit,
    /// and the same last bytes. An append then continues from the restored state and offset.
    fn saved_tail(
        &self,
        file_path: &str,
        signature: StatSignature,
        max_bytes: u64,
        positions: &dyn PositionSource,
        lifecycle_positions: Option<&dyn PositionSource>,
    ) -> Option<TranscriptRead> {
        let record = positions::TailRecord::read(&positions.take(file_path)?)?;
        if record.max_bytes != max_bytes as f64 || record.signature != signature {
            return None;
        }
        let visible = record.signals.as_ref().unwrap_or(&record.state);
        // With the text switch on, a pending question needs the full read, because no record holds question text. A wrap-up question
        // is a pending AskUserQuestion too, and its card text comes from that read.
        if self.questions.is_kept() && visible.has_question() {
            return None;
        }
        let signals = visible.finish();
        let guard = self.read_guard(file_path, signature.size as u64, record.guard_bytes).ok()??;
        if positions.digest(&guard) != record.guard {
            return None;
        }
        // A large log restores its lifecycle checkpoint from this record, so its own lifecycle record is not used as well.
        if let Some(positions) = lifecycle_positions.filter(|_| signature.size > max_bytes as f64) {
            positions.take(file_path);
        }
        let (state, offset) = (record.state, record.offset);
        Some(TranscriptRead { state, signals, offset, guard, is_tail_result: true, is_restored_tail: true })
    }

    /// A saved lifecycle for a transcript with no state in memory.
    fn saved_lifecycle(
        &self,
        file_path: &str,
        signature: StatSignature,
        positions: &dyn PositionSource,
    ) -> Option<LifecycleSeed> {
        let record = positions::LifecycleRecord::read(&positions.take(file_path)?)?;
        let saved = record.signature;
        if saved.dev != signature.dev
            || saved.ino != signature.ino
            || signature.size < saved.size
            || (signature.size == saved.size && saved != signature)
        {
            return None;
        }
        let guard = self.read_guard(file_path, saved.size as u64, record.guard_bytes).ok()??;
        if positions.digest(&guard) != record.guard {
            return None;
        }
        let guard_before = guard_before(&guard, saved.size as u64, record.offset);
        Some(LifecycleSeed { lifecycle: Arc::new(record.lifecycle), offset: record.offset, guard_before })
    }
}

/// What a grown file gives: the read of its new bytes, or a new read of its tail with this start of the lifecycle scan.
enum Append {
    Read(Box<TranscriptRead>),
    Seed(Option<LifecycleSeed>),
}

/// The part of `guard` before `offset`; the end of `guard` is at `size`.
fn guard_before(guard: &[u8], size: u64, offset: u64) -> Vec<u8> {
    guard[..guard.len().saturating_sub((size - offset) as usize)].to_vec()
}

/// The line rule of Node.js `readline`: LF, CR LF, CR, U+2028, and U+2029 end a line. The tail read splits only at LF.
#[derive(Default)]
struct Lines {
    /// The start of a line whose end is in a later chunk.
    buffer: Vec<u8>,
    /// The part of `buffer` that has no line end.
    searched: usize,
}

impl Lines {
    fn push(&mut self, chunk: &[u8], mut on_line: impl FnMut(&[u8]) -> Result<(), NoPrimitive>) -> ReadResult<()> {
        if self.buffer.len() > MAX_LINE_BYTES {
            return Err("Invalid string length".into());
        }
        self.buffer.extend_from_slice(chunk);
        let (mut start, mut at) = (0, self.searched);
        while at < self.buffer.len() {
            let length = match self.buffer[at..] {
                [b'\n', ..] => 1,
                [b'\r', b'\n', ..] => 2,
                [0xe2, 0x80, 0xa8 | 0xa9, ..] => 3,
                // The rest of this line end can be in the next chunk.
                [b'\r'] | [0xe2] | [0xe2, 0x80] => break,
                [b'\r', ..] => 1,
                _ => {
                    at += 1;
                    continue;
                }
            };
            on_line(&self.buffer[start..at])?;
            at += length;
            start = at;
        }
        self.buffer.drain(..start);
        self.searched = at - start;
        Ok(())
    }

    /// The last line, when the data has no line end there. As in Node.js, the bytes that wait for the rest of a character are left out.
    fn finish(self) -> Option<String> {
        if let Some(line) = self.buffer.strip_suffix(b"\r") {
            return Some(String::from_utf8_lossy(line).into_owned());
        }
        Some(Utf8Decoder::default().push(&self.buffer)).filter(|line| !line.is_empty())
    }
}
