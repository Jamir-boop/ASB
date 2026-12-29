//! The messages between sessions in the Claude transcripts (`src/claude-messages.mjs`). Bodies exist only while a line is parsed or a text request is
//! answered, never in the cache. The saved cache also has no path and no name.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::{Map, Value, json};

use super::{ActivitySource, Direction, MessageStatus, compare_times};
use crate::agy::screen::pattern;
use crate::claude::desktop::default_claude_projects_dir;
use crate::claude::envelope::{Envelope, parse_cross_session_envelope};
use crate::data_cache::{StatSignature, path_signature};
use crate::folder::read_dir_entries;
use crate::js::{self, NoPrimitive};
use crate::message_text::{body_hash, cut_text};
use crate::path;
use crate::platform::Platform;
use crate::program::log_error;
use crate::references::is_uuid;
use crate::runtime_text::{MAX_TEXT_LENGTH, buffer_text, read_range, too_long};
use crate::safe_file::{read_private_json, write_private_json};
use crate::usage::scan::path_key;

const CHUNK_BYTES: usize = 1024 * 1024;
const GUARD_BYTES: usize = 64;
/// A saved state that is a few minutes old still spares the full read after a restart; the appended bytes are small.
const SAVE_EVERY_MS: f64 = 5.0 * 60.0 * 1000.0;
const KEEP_MS: f64 = 30.0 * 86_400_000.0;
const NOT_SENT: &str = "Not sent";
/// A line above it is no text of Node.js, also with 3 bytes for each unit.
const MAX_LINE_BYTES: usize = 3 * MAX_TEXT_LENGTH;
const LONGEST_MARKER: &str = "<cross-session-message";

/// Only a line with one of these can have a message.
static MARKER: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new("SendMessage|send_message|<cross-session-message|success").expect("a constant pattern")
});

/// A message of a transcript.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeMessage {
    pub id: String,
    pub direction: Direction,
    /// The session of the transcript, or what the message names. A damaged transcript can have any JSON value as its session ID.
    pub from: Value,
    pub to: Value,
    /// The name of the other end, when no session ID names it.
    pub label: String,
    pub at_ms: f64,
    pub status: MessageStatus,
    pub reason: &'static str,
    pub hash: String,
    place: Place,
}

/// The line of a message. Only `text` uses it, and it never goes into a reply.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    file: Arc<str>,
    offset: u64,
    length: u64,
}

/// What the reader read since its start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MessageScanStats {
    pub read_bytes: u64,
    /// The part of `read_bytes` for single lines.
    pub line_bytes_read: u64,
    pub lines_read: u64,
}

/// `new` has the values of the engine; tests change single members.
pub struct ClaudeMessagesOptions {
    pub home_dir: String,
    /// The saved cache, or empty for none.
    pub state_file: String,
    pub platform: Platform,
    pub now: Box<dyn Fn() -> i64 + Send + Sync>,
    pub log: Box<dyn Fn(&str) + Send + Sync>,
    pub stat: fn(&str) -> io::Result<StatSignature>,
}

impl ClaudeMessagesOptions {
    pub fn new(home_dir: impl Into<String>, state_file: impl Into<String>) -> Self {
        Self {
            home_dir: home_dir.into(),
            state_file: state_file.into(),
            platform: Platform::CURRENT,
            now: Box::new(js::now_ms),
            log: Box::new(log_error),
            stat: |file| path_signature(file),
        }
    }
}

/// A message without its body.
#[derive(Clone, Debug)]
struct Row {
    id: String,
    direction: Direction,
    at_ms: f64,
    status: MessageStatus,
    reason: &'static str,
    /// A saved file can have a list with one hash, which no text has.
    hash: Value,
    offset: u64,
    length: u64,
    /// A loaded row has no session names before its line is read.
    names: Option<Names>,
}

#[derive(Clone, Debug)]
struct Names {
    from: Value,
    to: Value,
    label: String,
}

/// The messages of one transcript up to `offset`.
#[derive(Debug, Default)]
struct Entry {
    signature: StatSignature,
    offset: u64,
    /// The hash of the first bytes, and their number.
    first: Value,
    guard_length: usize,
    rows: Vec<Row>,
    /// The messages whose result is a failure.
    failed: IndexSet<String>,
    /// The entry comes from the saved cache, which has another order of the keys.
    is_loaded: bool,
}

#[derive(Default)]
struct State {
    entries: IndexMap<String, Entry>,
    is_loaded: bool,
    is_dirty: bool,
    saved_at_ms: Option<f64>,
}

/// The reader of the messages in the Claude transcripts, with its cache.
pub struct ClaudeMessages {
    options: ClaudeMessagesOptions,
    /// The scans run one after the other.
    state: Mutex<State>,
    read_bytes: AtomicU64,
    line_bytes_read: AtomicU64,
    lines_read: AtomicU64,
}

/// Why a transcript has no messages now. The scan goes on with the next one.
struct Unreadable;

impl From<io::Error> for Unreadable {
    fn from(_: io::Error) -> Self {
        Self
    }
}

impl From<NoPrimitive> for Unreadable {
    fn from(_: NoPrimitive) -> Self {
        Self
    }
}

/// A message as its line has it.
struct Message {
    id: String,
    direction: Direction,
    names: Names,
    at_ms: f64,
    body: String,
}

fn content_text(content: &Value) -> Result<String, NoPrimitive> {
    let Value::Array(items) = content else { return Ok(content.as_str().unwrap_or_default().to_owned()) };
    let texts = items.iter().filter(|item| item["type"] == "text").map(|item| match &item["text"] {
        text if js::truthy(text) => js::try_string_of(text),
        _ => Ok("".into()),
    });
    Ok(texts.collect::<Result<Vec<_>, _>>()?.join("\n"))
}

fn sent_message(item: &Value, session: &Value, at_ms: f64) -> Result<Option<Message>, NoPrimitive> {
    static TOOL_NAME: LazyLock<Regex> = LazyLock::new(|| pattern("(?:SendMessage|send_message)$"));
    static AGENT: LazyLock<Regex> = LazyLock::new(|| pattern("^a[0-9a-f]{16}$"));
    if item["type"] != "tool_use" || !TOOL_NAME.is_match(&js::try_string_of(&item["name"])?) {
        return Ok(None);
    }
    let input = &item["input"];
    let id = item["id"].as_str().filter(|id| !id.is_empty());
    let body = input["message"].as_str().map(js::trim).filter(|body| !body.is_empty());
    let to = if input["to"].is_null() { &input["session_id"] } else { &input["to"] };
    let to = to.as_str().filter(|to| !to.is_empty() && *to != "main" && !AGENT.is_match(to));
    let (Some(id), Some(body), Some(to)) = (id, body, to) else { return Ok(None) };
    // A socket address changes with each start and names no session: keep only its kind, so no path goes to the group.
    let is_socket = to.starts_with("uds:");
    let is_session = is_uuid(to) || strip_local(to).is_some_and(is_uuid);
    // A half of an emoji at the cut is U+FFFD (D-24 of the allowed differences): the label is only shown.
    let label = if is_socket || is_session { "".into() } else { js::utf16_slice(to, 0, Some(120)) };
    Ok(Some(Message {
        id: format!("claude:{id}"),
        direction: Direction::Out,
        names: Names {
            from: session.clone(),
            to: if is_socket { "uds:" } else { to }.into(),
            label: label.into_owned(),
        },
        at_ms,
        body: body.to_owned(),
    }))
}

/// The rest of a text with `local_` in any case.
fn strip_local(text: &str) -> Option<&str> {
    text.split_at_checked(6).filter(|(prefix, _)| prefix.eq_ignore_ascii_case("local_")).map(|(_, rest)| rest)
}

/// The messages of one transcript record.
fn messages_of(event: &Value, owner: &str) -> Result<Vec<Message>, NoPrimitive> {
    let Some(timestamp) = event.get("timestamp") else { return Ok(Vec::new()) };
    let Some(at_ms) = js::date_parse(&js::try_string_of(timestamp)?).map(|at_ms| at_ms as f64) else {
        return Ok(Vec::new());
    };
    let session = match &event["sessionId"] {
        session if js::truthy(session) => session.clone(),
        _ => owner.into(),
    };
    let content = &event["message"]["content"];
    if let Some(items) = content.as_array().filter(|_| event["type"] == "assistant") {
        return items.iter().filter_map(|item| sent_message(item, &session, at_ms).transpose()).collect();
    }
    let envelope = if event["type"] == "user" && event["isMeta"] == true {
        parse_cross_session_envelope(js::trim(&content_text(content)?), 199)
    } else if event["type"] == "attachment" && event["attachment"]["type"] == "queued_command" {
        let prompt = js::trim(event["attachment"]["prompt"].as_str().unwrap_or_default());
        Some(prompt)
            .filter(|prompt| prompt.ends_with("</cross-session-message>"))
            .and_then(|prompt| parse_cross_session_envelope(prompt, 0))
    } else {
        None
    };
    let id = event["uuid"].as_str().filter(|id| !id.is_empty());
    let (Some(Envelope { sender, name, body }), Some(id)) = (envelope, id) else { return Ok(Vec::new()) };
    Ok(vec![Message {
        id: format!("claude:{id}"),
        direction: Direction::In,
        names: Names { from: sender.into(), to: session, label: name },
        at_ms,
        body,
    }])
}

/// Adds the IDs of the messages that a tool result calls failed.
fn add_failed(failed: &mut IndexSet<String>, event: &Value) -> Result<(), NoPrimitive> {
    let items = event["message"]["content"].as_array().filter(|_| event["type"] == "user");
    for item in items.into_iter().flatten().filter(|item| item["type"] == "tool_result") {
        if event["toolUseResult"]["success"] == false
            || content_text(&item["content"])?.starts_with("{\"success\":false")
        {
            let id = item.get("tool_use_id").map_or(Ok("undefined".into()), js::try_string_of)?;
            failed.insert(format!("claude:{id}"));
        }
    }
    Ok(())
}

fn owner_of(file: &str) -> &str {
    let name = path::basename(file);
    name.strip_suffix(".jsonl").filter(|owner| !owner.is_empty()).unwrap_or(name)
}

impl Entry {
    /// Adds the messages of whole lines, which end with a newline.
    fn read_lines(&mut self, data: &[u8], owner: &str, since_ms: f64) -> Result<(), Unreadable> {
        let mut from = 0;
        while let Some(hit) = MARKER.find_at(data, from) {
            let start = data[..hit.start()].iter().rposition(|byte| *byte == b'\n').map_or(0, |newline| newline + 1);
            let end = data[hit.end()..].iter().position(|byte| *byte == b'\n').map_or(data.len(), |at| hit.end() + at);
            self.read_line(&buffer_text(&data[start..end])?, (start, end), owner, since_ms)?;
            from = data.len().min(end + 1);
        }
        self.offset += data.len() as u64;
        Ok(())
    }

    fn read_line(
        &mut self,
        line: &str,
        (start, end): (usize, usize),
        owner: &str,
        since_ms: f64,
    ) -> Result<(), Unreadable> {
        static MESSAGE: LazyLock<Regex> =
            LazyLock::new(|| pattern(r#"SendMessage|send_message|<cross-session-message|success\\?"\s*:\s*false"#));
        let Some(event) = Some(line).filter(|line| MESSAGE.is_match(line)).and_then(|line| js::parse(line).ok()) else {
            return Ok(());
        };
        let messages = messages_of(&event, owner)?.into_iter().filter(|message| message.at_ms >= since_ms);
        self.rows.extend(messages.map(|message| Row {
            id: message.id,
            direction: message.direction,
            at_ms: message.at_ms,
            status: MessageStatus::Accepted,
            reason: "",
            hash: body_hash(message.body).into(),
            offset: self.offset + start as u64,
            length: (end - start) as u64,
            names: Some(message.names),
        }));
        Ok(add_failed(&mut self.failed, &event)?)
    }

    fn to_value(&self) -> Value {
        let rows = self.rows.iter().map(|row| {
            json!([
                row.id,
                row.direction.name(),
                js::number(row.at_ms),
                row.status.name(),
                row.reason,
                row.hash,
                row.offset,
                row.length
            ])
        });
        let mut values = Map::from_iter([
            ("rows".to_owned(), rows.collect()),
            ("failed".to_owned(), self.failed.iter().map(String::as_str).collect()),
            ("size".to_owned(), js::number(self.signature.size)),
            ("offset".to_owned(), self.offset.into()),
            ("guardLength".to_owned(), self.guard_length.into()),
            ("ino".to_owned(), js::number(self.signature.ino)),
            ("dev".to_owned(), js::number(self.signature.dev)),
            ("mtimeMs".to_owned(), js::number(self.signature.mtime_ms)),
            ("ctimeMs".to_owned(), js::number(self.signature.ctime_ms)),
            ("first".to_owned(), self.first.clone()),
        ]);
        const NEW: [&str; 10] =
            ["offset", "rows", "failed", "ino", "dev", "size", "mtimeMs", "ctimeMs", "first", "guardLength"];
        const LOADED: [&str; 10] =
            ["size", "offset", "guardLength", "ino", "dev", "mtimeMs", "ctimeMs", "first", "rows", "failed"];
        let keys = if self.is_loaded { LOADED } else { NEW };
        keys.into_iter().filter_map(|key| values.remove_entry(key)).collect::<Map<_, _>>().into()
    }

    /// An entry of the saved cache; `None` when a part of it is not valid.
    fn from_value(entry: &Value) -> Option<Self> {
        let whole = |key: &str| entry[key].as_f64().filter(|value| value.fract() == 0.0 && *value >= 0.0);
        let safe = |key: &str| whole(key).filter(|value| *value <= MAX_SAFE_INTEGER);
        let (size, offset, guard_length) = (safe("size")?, safe("offset")?, safe("guardLength")?);
        let signature = StatSignature {
            size,
            // An NTFS file ID can be above 2^53. `ino` and `dev` are only compared, so a whole number above it keeps the saved scan.
            ino: whole("ino")?,
            dev: whole("dev")?,
            mtime_ms: entry["mtimeMs"].as_f64()?,
            ctime_ms: entry["ctimeMs"].as_f64()?,
        };
        if offset > size || guard_length > GUARD_BYTES as f64 || guard_length > size || !is_hash(&entry["first"]) {
            return None;
        }
        let failed = entry["failed"].as_array()?.iter().map(|id| id.as_str().map(str::to_owned));
        Some(Self {
            signature,
            offset: offset as u64,
            first: entry["first"].clone(),
            guard_length: guard_length as usize,
            failed: failed.collect::<Option<_>>()?,
            rows: entry["rows"].as_array()?.iter().map(|row| Row::from_value(row, offset)).collect::<Option<_>>()?,
            is_loaded: true,
        })
    }
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `/^[a-f0-9]{16}$/.test(value)`, which also takes a list with one hash.
fn is_hash(value: &Value) -> bool {
    js::try_string_of(value)
        .is_ok_and(|text| text.len() == 16 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
}

impl Row {
    fn from_value(row: &Value, end: f64) -> Option<Self> {
        let [id, direction, at_ms, status, reason, hash, offset, length] = row.as_array()?.as_slice() else {
            return None;
        };
        let place = |value: &Value| {
            value.as_f64().filter(|value| value.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(value))
        };
        let (offset, length) = (place(offset)?, place(length)?);
        if !is_hash(hash) || offset + length > end {
            return None;
        }
        let direction = Direction::from_name(direction.as_str()?).filter(|direction| *direction != Direction::Both)?;
        Some(Self {
            id: id.as_str()?.to_owned(),
            direction,
            at_ms: at_ms.as_f64()?,
            status: [MessageStatus::Accepted, MessageStatus::NotSent]
                .into_iter()
                .find(|known| status == known.name())?,
            reason: ["", NOT_SENT].into_iter().find(|known| reason == known)?,
            hash: hash.clone(),
            offset: offset as u64,
            length: length as u64,
            names: None,
        })
    }
}

impl ClaudeMessages {
    pub fn new(options: ClaudeMessagesOptions) -> Self {
        Self {
            options,
            state: Mutex::default(),
            read_bytes: AtomicU64::new(0),
            line_bytes_read: AtomicU64::new(0),
            lines_read: AtomicU64::new(0),
        }
    }

    pub fn stats(&self) -> MessageScanStats {
        MessageScanStats {
            read_bytes: self.read_bytes.load(Ordering::Relaxed),
            line_bytes_read: self.line_bytes_read.load(Ordering::Relaxed),
            lines_read: self.lines_read.load(Ordering::Relaxed),
        }
    }

    /// Paths and message bodies never go to disk. A live listing supplies the path for each saved file key.
    fn load(&self, state: &mut State) {
        if state.is_loaded || self.options.state_file.is_empty() {
            return;
        }
        state.is_loaded = true;
        let Some(document) = read_private_json(&self.options.state_file, self.options.platform) else { return };
        let files = document["files"].as_object().filter(|_| js::is_object(&document["files"]));
        let Some(files) = files.filter(|_| document["version"].as_f64() == Some(1.0)) else { return };
        let is_key = |key: &str| key.len() == 64 && key.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        let entries = files.iter().filter(|(key, _)| is_key(key));
        state.entries.extend(entries.filter_map(|(key, entry)| Some((key.clone(), Entry::from_value(entry)?))));
    }

    fn save(&self, state: &mut State) {
        let now_ms = (self.options.now)() as f64;
        let is_early = state.saved_at_ms.is_some_and(|saved_at_ms| now_ms - saved_at_ms < SAVE_EVERY_MS);
        if self.options.state_file.is_empty() || !state.is_dirty || is_early {
            return;
        }
        let files: Map<String, Value> =
            state.entries.iter().map(|(key, entry)| (key.clone(), entry.to_value())).collect();
        let document = json!({ "version": 1, "files": files });
        match write_private_json(&self.options.state_file, &document, self.options.platform) {
            Ok(()) => (state.is_dirty, state.saved_at_ms) = (false, Some((self.options.now)() as f64)),
            Err(_) => (self.options.log)("ASB cannot save its Claude message cache. It keeps the old file."),
        }
    }

    /// Reads the new lines of a transcript into its entry.
    fn scan(
        &self,
        state: &mut State,
        key: &str,
        file: &str,
        stat: StatSignature,
        since_ms: f64,
    ) -> Result<(), Unreadable> {
        if state.entries.get(key).is_some_and(|entry| entry.signature == stat) {
            return Ok(());
        }
        let mut handle = File::open(file)?;
        let size = stat.size as u64;
        let mut guard = read_range(&handle, 0, size.min(GUARD_BYTES as u64))?;
        guard.resize(size.min(GUARD_BYTES as u64) as usize, 0);
        self.read_bytes.fetch_add(guard.len() as u64, Ordering::Relaxed);
        let old = state.entries.get_mut(key).filter(|entry| {
            (entry.signature.ino, entry.signature.dev) == (stat.ino, stat.dev)
                && stat.size > entry.signature.size
                && entry.first == body_hash(&guard[..entry.guard_length.min(guard.len())])
        });
        let mut new = Entry::default();
        let is_new = old.is_none();
        let entry = old.unwrap_or(&mut new);
        self.read_new_lines(&mut handle, entry, size, owner_of(file), since_ms, MAX_LINE_BYTES)?;
        entry.signature = stat;
        entry.first = body_hash(&guard).into();
        entry.guard_length = guard.len();
        if is_new {
            state.entries.insert(key.to_owned(), new);
        }
        state.is_dirty = true;
        Ok(())
    }

    fn read_new_lines(
        &self,
        handle: &mut File,
        entry: &mut Entry,
        size: u64,
        owner: &str,
        since_ms: f64,
        max_line_bytes: usize,
    ) -> Result<(), Unreadable> {
        let mut position = entry.offset;
        handle.seek(SeekFrom::Start(position))?;
        let mut buffer = vec![0; CHUNK_BYTES.min(size.saturating_sub(position) as usize)];
        // The start of a line whose end is in a later chunk.
        let mut pending = Vec::new();
        // The bytes of this line that are not in `pending` any more, and whether they have a marker.
        let (mut dropped, mut is_marked) = (0, false);
        while position < size {
            let length = buffer.len().min((size - position) as usize);
            let count = handle.read(&mut buffer[..length])?;
            if count == 0 {
                break;
            }
            self.read_bytes.fetch_add(count as u64, Ordering::Relaxed);
            position += count as u64;
            let mut chunk = &buffer[..count];
            if !pending.is_empty() {
                let Some(newline) = chunk.iter().position(|byte| *byte == b'\n') else {
                    pending.extend_from_slice(chunk);
                    // Do not keep more of such a line in memory. Its last bytes can be the start of a marker.
                    if dropped > 0 || pending.len() > max_line_bytes {
                        is_marked = is_marked || MARKER.is_match(&pending);
                        let rest = pending.split_off(pending.len() - (LONGEST_MARKER.len() - 1));
                        dropped += pending.len() as u64;
                        pending = rest;
                    }
                    continue;
                };
                pending.extend_from_slice(&chunk[..=newline]);
                if dropped == 0 {
                    entry.read_lines(&pending, owner, since_ms)?;
                } else if is_marked || MARKER.is_match(&pending) {
                    return Err(too_long().into());
                } else {
                    // Node.js makes no text of a line without a marker, so its length is no error.
                    entry.offset += dropped + pending.len() as u64;
                    dropped = 0;
                }
                pending.clear();
                chunk = &chunk[newline + 1..];
            }
            if let Some(newline) = chunk.iter().rposition(|byte| *byte == b'\n') {
                entry.read_lines(&chunk[..=newline], owner, since_ms)?;
                chunk = &chunk[newline + 1..];
            }
            pending.extend_from_slice(chunk);
        }
        Ok(())
    }

    /// The messages from `since_ms` of the enabled Claude sources, oldest first.
    pub fn records(&self, sources: &[ActivitySource], since_ms: f64) -> Vec<ClaudeMessage> {
        let state = &mut *self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.load(state);
        let roots: IndexSet<String> = sources
            .iter()
            .filter(|source| source.enabled && source.provider == "claude-desktop-code")
            .filter_map(|source| match source.projects_dir.as_str() {
                "" => path::resolve_here(&default_claude_projects_dir(&self.options.home_dir)).ok(),
                folder => path::resolve_here(folder).ok(),
            })
            .collect();
        // Cache the retention window, so a later request for a longer period does not miss records.
        let keep_since_ms = (self.options.now)() as f64 - KEEP_MS;
        let cutoff = since_ms.max(keep_since_ms);
        let mut seen = IndexSet::new();
        let mut found = IndexMap::new();
        let mut failed = IndexSet::new();
        for (file, stat) in roots.iter().flat_map(|root| self.transcripts(root)) {
            if stat.mtime_ms < keep_since_ms {
                continue;
            }
            let key = path_key(&file);
            if stat.mtime_ms >= cutoff && self.scan(state, &key, &file, stat, keep_since_ms).is_ok() {
                let State { entries, is_dirty, .. } = state;
                if let Some(entry) = entries.get_mut(&key) {
                    let count = entry.rows.len();
                    entry.rows.retain(|row| row.at_ms >= keep_since_ms);
                    *is_dirty |= entry.rows.len() != count;
                    failed.extend(entry.failed.iter().cloned());
                    self.add_messages(entry, &file.into(), cutoff, &mut found);
                }
            }
            seen.insert(key);
        }
        let count = state.entries.len();
        state.entries.retain(|key, _| seen.contains(key));
        state.is_dirty |= state.entries.len() != count;
        self.save(state);
        let mut messages: Vec<ClaudeMessage> = found.into_values().collect();
        messages.sort_by(|left, right| {
            compare_times(left.at_ms, right.at_ms).then_with(|| js::locale_compare(&left.id, &right.id))
        });
        for message in messages.iter_mut().filter(|message| failed.contains(&message.id)) {
            (message.status, message.reason) = (MessageStatus::NotSent, NOT_SENT);
        }
        messages
    }

    /// The transcripts of a projects folder.
    fn transcripts(&self, root: &str) -> impl Iterator<Item = (String, StatSignature)> {
        let entries = |folder: &str| read_dir_entries(folder).unwrap_or_default().into_iter();
        let projects = entries(root).filter(|entry| entry.file_type.is_dir());
        let folders = projects.map(|project| path::join(&[root, &project.name]));
        let files = folders.flat_map(move |folder| {
            entries(&folder)
                .filter(|entry| entry.file_type.is_file() && entry.name.ends_with(".jsonl"))
                .map(move |entry| path::join(&[&folder, &entry.name]))
        });
        files.filter_map(|file| (self.options.stat)(&file).ok().map(|stat| (file, stat)))
    }

    fn add_messages(
        &self,
        entry: &mut Entry,
        file: &Arc<str>,
        cutoff: f64,
        found: &mut IndexMap<String, ClaudeMessage>,
    ) {
        for row in entry.rows.iter_mut().filter(|row| row.at_ms >= cutoff) {
            if found.contains_key(&row.id) {
                continue;
            }
            let place = Place { file: file.clone(), offset: row.offset, length: row.length };
            if row.names.is_none() {
                row.names = self.read_message(&place, &row.id, &row.hash).map(|message| message.names);
            }
            let Some(names) = row.names.clone() else { continue };
            let message = ClaudeMessage {
                id: row.id.clone(),
                direction: row.direction,
                from: names.from,
                to: names.to,
                label: names.label,
                at_ms: row.at_ms,
                status: row.status,
                reason: row.reason,
                hash: js::string_of(&row.hash).into_owned(),
                place,
            };
            found.insert(row.id.clone(), message);
        }
    }

    /// A loaded record has no session names. Reads its one line to restore them; bodies stay out of both caches.
    fn read_message(&self, place: &Place, id: &str, hash: &Value) -> Option<Message> {
        let bytes = read_range(&File::open(&*place.file).ok()?, place.offset, place.length).ok()?;
        self.read_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        self.line_bytes_read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        self.lines_read.fetch_add(1, Ordering::Relaxed);
        if bytes.len() as u64 != place.length {
            return None;
        }
        let event = js::parse(&buffer_text(&bytes).ok()?).ok()?;
        let messages = messages_of(&event, owner_of(&place.file)).ok()?;
        messages.into_iter().find(|message| message.id == id).filter(|message| *hash == body_hash(&message.body))
    }

    /// The body of a message, cut to the limit; `None` when its line changed.
    pub fn text(&self, message: &ClaudeMessage) -> Option<String> {
        let read = self.read_message(&message.place, &message.id, &message.hash.as_str().into())?;
        Some(cut_text(&read.body).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn sent(id: &str) -> String {
        let input = json!({ "to": "beta-helper", "message": "Synthetic body." });
        let content = json!([{ "type": "tool_use", "name": "SendMessage", "id": id, "input": input }]);
        json!({ "type": "assistant", "timestamp": "2026-10-20T12:30:00Z", "message": { "content": content } })
            .to_string()
    }

    /// The entry in its saved form; `None` when the file is not readable.
    fn read(data: &[u8], max_line_bytes: usize) -> Option<Value> {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(data).unwrap();
        let reader = ClaudeMessages::new(ClaudeMessagesOptions::new("", ""));
        let mut entry = Entry::default();
        reader.read_new_lines(&mut file, &mut entry, data.len() as u64, "owner", 0.0, max_line_bytes).ok()?;
        Some(entry.to_value())
    }

    #[test]
    fn a_line_above_the_limit_is_an_error_only_with_a_marker_also_across_chunks() {
        let (first, last) = (format!("{}\n", sent("t1")), format!("\n{}\n", sent("t2")));
        let file = |line: &[u8]| [first.as_bytes(), line, last.as_bytes()].concat();
        let limit = 2 * CHUNK_BYTES;
        for length in [limit - CHUNK_BYTES, limit, limit + 1, 3 * CHUNK_BYTES - first.len(), 5 * CHUNK_BYTES + 7] {
            let data = file(&vec![0; length]);
            let found = read(&data, limit).unwrap();
            assert_eq!(found["rows"].as_array().unwrap().len(), 2, "{length}");
            assert_eq!(found, read(&data, usize::MAX).unwrap(), "{length}");
        }
        let length = 5 * CHUNK_BYTES + 7;
        for marker in ["SendMessage", "send_message", LONGEST_MARKER, "success"] {
            let borders = (1..=5).map(|chunk| chunk * CHUNK_BYTES - first.len());
            let places =
                borders.flat_map(|border| [border - marker.len(), border - marker.len() + 1, border - 1, border]);
            for place in places.chain([0, length - marker.len()]) {
                let mut line = vec![0; length];
                let end = length.min(place + marker.len());
                line[place..end].copy_from_slice(&marker.as_bytes()[..end - place]);
                assert_eq!(read(&file(&line), limit).is_none(), end == place + marker.len(), "{marker} at {place}");
            }
        }
        // A line with no end is no error: the next scan reads it again.
        let open = [first.as_bytes(), b"SendMessage", &vec![0; length]].concat();
        assert_eq!(read(&open, limit).unwrap()["offset"], first.len());
    }
}
