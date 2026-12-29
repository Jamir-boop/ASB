//! Reader positions on disk (port of `src/reader-positions.mjs`): a new engine resumes the Codex and Claude lifecycle scans where the last
//! engine stopped. The file holds numbers, booleans, fixed kinds, IDs, keyed digests, and the Claude row fields (folders, titles, model,
//! version, entrypoint, agent name, branch): no message text, question text, prompt, or tool text. A missing, damaged, old, or foreign file,
//! or a record that does not agree with its log, gives the full read of a new engine.

use std::cmp::Ordering;
use std::fs;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering as Memory};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::thread::{self, Builder};
use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use indexmap::IndexMap;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::claude::positions::{ClaudeLifecyclePositions, ClaudeTailPositions};
use crate::claude::remote::ClaudeSources;
use crate::codex::rows::CodexReader;
use crate::js::{self, NoPrimitive};
use crate::path;
use crate::platform::{Env, Platform};
use crate::platform_paths::cache_dir;
use crate::positions_api::{PositionSection, PositionSource};
use crate::program::log_error;
use crate::runtime_text::{SystemCall as _, read_text_of, uninterrupted};
use crate::safe_file::{create_private_dir, mode, open_private_file, owned, set_mode, write_atomic};

pub const READER_POSITIONS_VERSION: u32 = 2;
pub const MAX_POSITION_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_POSITION_RECORDS: usize = 5000;
pub const MAX_POSITION_RECORD_BYTES: usize = 256 * 1024;
pub const MAX_POSITION_AGE_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1000.0;
pub const POSITION_SAVE_INTERVAL_MS: i64 = 10 * 60 * 1000;
const KEY_WAIT: Duration = Duration::from_secs(3);
const SAVE_DELAY: Duration = Duration::from_millis(100);
const KEY_CHECK: &str = "asb reader positions key check";
const UNSAFE_FOLDER: &str =
    "ASB does not use its reader positions: the cache folder is a link or belongs to another user.";

pub fn reader_positions_path(env: &Env, platform: Platform, home: &str) -> String {
    let join = if platform.is_windows() { path::win32::join } else { path::posix::join };
    join(&[&cache_dir(env, platform, home), "readers", "positions.json"])
}

/// Gives the key of the digests, or `None` when there is none.
pub type KeyReader = Box<dyn FnOnce() -> Option<Vec<u8>> + Send>;

pub struct PositionOptions {
    pub file: String,
    pub key: KeyReader,
    pub platform: Platform,
    pub now_ms: Box<dyn Fn() -> i64 + Send + Sync>,
    pub log: Box<dyn Fn(&str) + Send + Sync>,
    pub key_wait: Duration,
    pub save_delay: Duration,
    pub max_file_bytes: u64,
}

impl PositionOptions {
    pub fn new(file: impl Into<String>, key: impl FnOnce() -> Option<Vec<u8>> + Send + 'static) -> Self {
        Self {
            file: file.into(),
            key: Box::new(key),
            platform: Platform::CURRENT,
            now_ms: Box::new(js::now_ms),
            log: Box::new(log_error),
            key_wait: KEY_WAIT,
            save_delay: SAVE_DELAY,
            max_file_bytes: MAX_POSITION_FILE_BYTES,
        }
    }
}

/// One section for each kind of saved result, in file order. `codexTail` holds the tail signals of a plain Codex log or the whole-log signals
/// of a compressed Codex log that has not changed. `claudeTail` holds the tail signals of a Claude transcript of any size that has not
/// changed. `remote` holds the cache entries that are not a session list.
pub fn reader_sections(codex: &CodexReader, claude: &ClaudeSources) -> [Arc<dyn PositionSection>; 5] {
    let [codex_lifecycle, codex_tail] = codex.position_sections();
    [
        codex_lifecycle,
        Arc::new(ClaudeLifecyclePositions(claude.local.clone())),
        codex_tail,
        Arc::new(ClaudeTailPositions(claude.local.clone())),
        claude.remote.position_section(),
    ]
}

/// The first 16 bytes of an HMAC-SHA-256 as hexadecimal digits. A start makes thousands of them, so the state after the key is kept.
#[derive(Clone)]
struct KeyedDigest(Hmac<Sha256>);

impl KeyedDigest {
    fn new(key: &[u8]) -> Option<Self> {
        Hmac::new_from_slice(key).ok().map(Self)
    }

    fn of(&self, bytes: &[u8]) -> String {
        let digest = self.0.clone().chain_update(bytes).finalize().into_bytes();
        digest[..16].iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn record_key(&self, section: &dyn PositionSection, file_path: &str) -> String {
        self.of(format!("{}\0{file_path}", section.name()).as_bytes())
    }
}

/// The records that no reader took in this run, by key. A record that a reader took leaves an empty place, so the others keep their order.
type SavedRecords = Arc<Mutex<IndexMap<String, Option<Arc<Value>>>>>;

struct Section {
    reader: Arc<dyn PositionSection>,
    saved: SavedRecords,
}

struct SectionSource {
    reader: Arc<dyn PositionSection>,
    saved: SavedRecords,
    digest: KeyedDigest,
}

impl PositionSource for SectionSource {
    fn take(&self, file_path: &str) -> Option<Value> {
        let key = self.digest.record_key(&*self.reader, file_path);
        let record = lock(&self.saved).get_mut(&key)?.take()?;
        self.reader.valid(&record).then(|| Arc::unwrap_or_clone(record))
    }

    fn digest(&self, bytes: &[u8]) -> String {
        self.digest.of(bytes)
    }
}

/// What the last save left.
#[derive(Default)]
struct Written {
    digest: Option<[u8; 32]>,
    at_ms: Option<i64>,
    /// The last total of records that did not fit the file limit.
    logged_file_limit: Option<usize>,
}

/// The positions folder must be a real folder of this user. Linux also needs mode 0700: a save sets it, a load needs it.
enum Folder {
    Private,
    OtherMode,
    Unsafe,
}

/// The store. Each section has a format version (next to its record check), so a change of the meaning of a saved field drops only its
/// records; a code edit that keeps the meaning and the reader rules keeps the version, so the records stay. Each call can block: `ready` for
/// the key and the file, and the two saves for the write. The engine does not wait for the end of `scan_done`.
pub struct ReaderPositions {
    file: String,
    platform: Platform,
    now_ms: Box<dyn Fn() -> i64 + Send + Sync>,
    log: Box<dyn Fn(&str) + Send + Sync>,
    key_wait: Duration,
    save_delay: Duration,
    max_file_bytes: u64,
    sections: Vec<Section>,
    key: Mutex<Option<KeyReader>>,
    is_started: AtomicBool,
    /// `None`: no key, so this run reads and saves nothing.
    loaded: OnceLock<Option<KeyedDigest>>,
    is_off: AtomicBool,
    /// Saves run one at a time.
    written: Mutex<Written>,
}

/// No code panics with these locks in a state that a later reader must not see.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The baseline tests the text of any value, so a list with one digest passes too.
fn is_hex32(value: Option<&Value>) -> Result<bool, NoPrimitive> {
    let is_digit = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    let text = value.map(js::try_string_of).transpose()?;
    Ok(text.is_some_and(|text| text.len() == 32 && text.bytes().all(is_digit)))
}

fn at_ms_of(record: &Value) -> f64 {
    record.get("atMs").and_then(Value::as_f64).unwrap_or(-1.0)
}

/// The cheap checks. The full check of a record (`PositionSection::valid`) runs only when a reader takes it, or before a record is written
/// again.
fn is_usable(record: &Value, now_ms: i64) -> Result<bool, NoPrimitive> {
    let at_ms = at_ms_of(record);
    Ok(is_hex32(record.get("k"))?
        && is_hex32(record.get("guard"))?
        && at_ms >= 0.0
        && now_ms as f64 - at_ms <= MAX_POSITION_AGE_MS)
}

fn section_text(section: &Section, records: &[String]) -> String {
    let (name, version) = (section.reader.name(), section.reader.version());
    format!(r#","{name}":{{"version":"{version}","records":[{}]}}"#, records.join(","))
}

impl ReaderPositions {
    /// `sections` are in the order of the file: `reader_sections`.
    pub fn new(options: PositionOptions, sections: impl IntoIterator<Item = Arc<dyn PositionSection>>) -> Self {
        let PositionOptions { file, key, platform, now_ms, log, key_wait, save_delay, max_file_bytes } = options;
        Self {
            file,
            platform,
            now_ms,
            log,
            key_wait,
            save_delay,
            max_file_bytes,
            sections: sections.into_iter().map(|reader| Section { reader, saved: Arc::default() }).collect(),
            key: Mutex::new(Some(key)),
            is_started: AtomicBool::new(false),
            loaded: OnceLock::new(),
            is_off: AtomicBool::new(false),
            written: Mutex::default(),
        }
    }

    /// Loads the file for the readers, once.
    pub fn ready(&self) {
        self.is_started.store(true, Memory::Relaxed);
        self.loaded();
    }

    /// A save after a scan, at most once in 10 minutes.
    pub fn scan_done(&self) {
        self.save(false);
    }

    pub fn flush(&self) {
        self.save(true);
    }

    fn loaded(&self) -> Option<&KeyedDigest> {
        self.loaded.get_or_init(|| self.load()).as_ref()
    }

    fn load(&self) -> Option<KeyedDigest> {
        let key = lock(&self.key).take()?;
        let (sender, receiver) = mpsc::channel();
        // The system can give no thread: then there are no positions, as for a key that does not come.
        Builder::new().spawn(move || sender.send(key())).ok()?;
        let key = receiver.recv_timeout(self.key_wait).ok().flatten().filter(|key| !key.is_empty())?;
        let digest = KeyedDigest::new(&key)?;
        self.load_records(&digest).ok()?;
        if !self.is_off.load(Memory::Relaxed) {
            for section in &self.sections {
                let Section { reader, saved } = section;
                let source = SectionSource { reader: reader.clone(), saved: saved.clone(), digest: digest.clone() };
                reader.use_positions(Some(Arc::new(source)));
            }
        }
        Some(digest)
    }

    /// An error ends the use of the positions in this run.
    fn load_records(&self, digest: &KeyedDigest) -> Result<(), NoPrimitive> {
        let Some(file) = self.read_private_file().and_then(|text| js::parse(&text).ok()) else { return Ok(()) };
        let is_version = file.get("version").and_then(Value::as_f64) == Some(f64::from(READER_POSITIONS_VERSION));
        let key_check = file.get("keyCheck").and_then(Value::as_str);
        if !is_version || key_check != Some(&digest.of(KEY_CHECK.as_bytes())) {
            return Ok(());
        }
        let now_ms = (self.now_ms)();
        // A section with another format version, or with no records (a file of phase 1 has no claude section), loads nothing.
        for section in &self.sections {
            let part = file.get(section.reader.name());
            let part =
                part.filter(|part| part.get("version").and_then(Value::as_str) == Some(section.reader.version()));
            let Some(Value::Array(records)) = part.and_then(|part| part.get("records")) else { continue };
            let mut saved = lock(&section.saved);
            for record in records {
                if !is_usable(record, now_ms)? {
                    continue;
                }
                // A key that is no text belongs to no log and is equal to no other key, but its record is written again.
                let own_key = || format!("\0{}", saved.len());
                let key = record.get("k").and_then(Value::as_str).map_or_else(own_key, str::to_owned);
                let is_older =
                    |kept: &Option<Arc<Value>>| kept.as_ref().is_some_and(|kept| at_ms_of(kept) > at_ms_of(record));
                if !saved.get(&key).is_some_and(is_older) {
                    saved.insert(key, Some(Arc::new(record.clone())));
                }
            }
        }
        Ok(())
    }

    fn read_private_file(&self) -> Option<String> {
        match self.folder().ok()? {
            Folder::Private => {}
            Folder::OtherMode => return None,
            Folder::Unsafe => {
                self.turn_off();
                return None;
            }
        }
        let file = open_private_file(&self.file, self.platform).ok()??;
        if uninterrupted(|| file.metadata()).ok()?.len() > self.max_file_bytes {
            return None;
        }
        read_text_of(file).ok()
    }

    fn folder(&self) -> io::Result<Folder> {
        let directory = path::dirname(&self.file);
        let info = uninterrupted(|| fs::symlink_metadata(directory)).with_path("lstat", directory)?;
        Ok(if !info.is_dir() || !owned(&info, self.platform) {
            Folder::Unsafe
        } else if self.platform.is_windows() || mode(&info) & 0o777 == 0o700 {
            Folder::Private
        } else {
            Folder::OtherMode
        })
    }

    fn turn_off(&self) {
        if !self.is_off.swap(true, Memory::Relaxed) {
            (self.log)(UNSAFE_FOLDER);
        }
        for section in &self.sections {
            section.reader.use_positions(None);
        }
    }

    fn save(&self, is_forced: bool) {
        if !self.is_started.load(Memory::Relaxed) {
            return;
        }
        let mut written = lock(&self.written);
        let Some(digest) = self.loaded().filter(|_| !self.is_off.load(Memory::Relaxed)) else { return };
        let mut now_ms = (self.now_ms)();
        if !is_forced {
            if written.at_ms.is_some_and(|at_ms| now_ms - at_ms < POSITION_SAVE_INTERVAL_MS) {
                return;
            }
            // A save after a scan starts a moment later, so the rows of that scan go out before the work on the records.
            if !self.save_delay.is_zero() {
                thread::sleep(self.save_delay);
                now_ms = (self.now_ms)();
            }
        }
        // The step below is the cost of every record, so it runs at most once in 10 minutes, also when the text did not change.
        written.at_ms = Some(now_ms);
        let text = self.serialize(now_ms, digest, &mut written.logged_file_limit);
        let text_digest = Sha256::digest(&text).into();
        if written.digest == Some(text_digest) {
            return;
        }
        match self.write_file(&text) {
            Ok(true) => written.digest = Some(text_digest),
            Ok(false) => self.turn_off(),
            Err(_) => (self.log)("ASB cannot save its reader positions. It keeps the old file."),
        }
    }

    /// The records of a section: the ones that no reader took, then the results of the reader.
    fn records_of(&self, section: &Section, now_ms: i64, digest: &KeyedDigest) -> IndexMap<String, Arc<Value>> {
        let reader = &*section.reader;
        let saved =
            lock(&section.saved).iter().filter_map(|(key, record)| Some((key.clone(), record.clone()?))).collect();
        let mut records: IndexMap<String, Arc<Value>> = saved;
        records.retain(|_, record| reader.valid(record));
        for record in reader.records() {
            let key = digest.record_key(reader, &record.file_path);
            let mut entry = record.entry;
            entry.insert("guard".to_owned(), digest.of(&record.guard).into());
            entry.shift_insert(0, "k".to_owned(), key.clone().into());
            let entry = Value::Object(entry);
            // A record with an ID that is not a plain ID is not written: that log gets a full read at the next start.
            if is_usable(&entry, now_ms).unwrap_or(false) && reader.valid(&entry) {
                records.insert(key, Arc::new(entry));
            }
        }
        records
    }

    fn serialize(&self, now_ms: i64, digest: &KeyedDigest, logged_file_limit: &mut Option<usize>) -> String {
        let mut all: Vec<(usize, Arc<Value>)> = Vec::new();
        for (index, section) in self.sections.iter().enumerate() {
            all.extend(self.records_of(section, now_ms, digest).into_values().map(|record| (index, record)));
        }
        all.sort_by(|(_, a), (_, b)| at_ms_of(b).partial_cmp(&at_ms_of(a)).unwrap_or(Ordering::Equal));
        let key_check = digest.of(KEY_CHECK.as_bytes());
        let head = format!(r#"{{"version":{READER_POSITIONS_VERSION},"keyCheck":"{key_check}""#);
        // The limits are in bytes, and the file is UTF-8, so a title or a folder with other characters counts by its encoded size.
        // The length comes from the same template as the text below, so a change of the format cannot make the count drift.
        let empty: usize = self.sections.iter().map(|section| section_text(section, &[]).len()).sum();
        let mut bytes = head.len() + 1 + empty;
        let mut kept = vec![Vec::new(); self.sections.len()];
        let mut dropped = vec![0; self.sections.len()];
        // The newest records of all sections share the file limit; each section keeps at most its own count.
        let mut is_cut = false;
        for (index, record) in all {
            if is_cut {
                dropped[index] += 1;
                continue;
            }
            if kept[index].len() >= MAX_POSITION_RECORDS {
                continue;
            }
            let text = js::stringify(&record);
            if text.len() > MAX_POSITION_RECORD_BYTES {
                continue;
            }
            if (bytes + text.len() + 1) as u64 > self.max_file_bytes {
                dropped[index] += 1;
                is_cut = true;
                continue;
            }
            bytes += text.len() + 1;
            kept[index].push(text);
        }
        self.log_file_limit(&dropped, logged_file_limit);
        let sections = self.sections.iter().zip(&kept).map(|(section, records)| section_text(section, records));
        format!("{head}{}}}", sections.collect::<String>())
    }

    /// One line for each new total of records that did not fit.
    fn log_file_limit(&self, dropped: &[usize], logged: &mut Option<usize>) {
        let total: usize = dropped.iter().sum();
        if total == 0 || *logged == Some(total) {
            return;
        }
        *logged = Some(total);
        let sections = self.sections.iter().zip(dropped).filter(|(_, count)| **count > 0);
        let list: Vec<String> = sections.map(|(section, count)| format!("{} {count}", section.reader.name())).collect();
        let limit = js::number_text(self.max_file_bytes as f64 / 1_048_576.0);
        let list = list.join(", ");
        (self.log)(&format!("ASB reader positions: {total} records did not fit in the {limit} MiB file ({list})."));
    }

    /// `false` when the folder is not safe, and then nothing is written.
    fn write_file(&self, text: &str) -> io::Result<bool> {
        let directory = path::dirname(&self.file);
        create_private_dir(directory)?;
        match self.folder()? {
            Folder::Private => {}
            Folder::OtherMode => uninterrupted(|| set_mode(directory, 0o700))?,
            Folder::Unsafe => return Ok(false),
        }
        write_atomic(&self.file, text.as_bytes(), 0o600)?;
        Ok(true)
    }
}
