//! The last list of the board on the disk (`last-list.json`). A new engine shows it until its first scan ends. The format is the one of
//! `src/dashboard-snapshot.mjs`, and each version reads the file of the other one.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::io::{self, Read as _, Write as _};
use std::rc::Rc;

use asb_core::js::{self, Lossless, Units};
use asb_core::path::dirname;
use asb_core::platform::Platform;
use asb_core::process::random_hex;
use asb_core::reader::LoadError;
use asb_core::row::key;
use asb_core::runtime_text::uninterrupted;
use asb_core::safe_file::{self, TemporaryFile, create_private_dir, open_no_follow, owned, set_mode};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::task::{spawn_blocking, spawn_local, yield_now};

use crate::board::Board;
use crate::snapshot::SharedBoard;
use crate::usage::{Clock, LocalFuture, Shared};

const VERSION: i64 = 1;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const WRITE_MS: f64 = 30_000.0;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const LIST_KEYS: [&str; 8] = [
    "threads",
    "summary",
    "providers",
    "messages",
    "pinnedOrder",
    "refreshIntervalMs",
    "persistentUnread",
    "sourcesRevision",
];
const SUMMARY_KEYS: [&str; 3] = ["needs", "working", "total"];
/// The provider of the retired Duet rows, which an old file can have.
const DUET: &str = "claude-duet";
/// The phone message fields are read at each scan, never from the saved list.
const LIVE_KEYS: [&str; 5] = [key::CAN_RESUME, key::CAN_WAKE, key::CAN_MESSAGE, key::CAN_ATTACH, key::MESSAGE_REASON];

/// The revision of the app sources; `None` for no source registry.
pub type ReadRevision = Rc<dyn Fn() -> LocalFuture<Result<Option<String>, LoadError>>>;

/// The saved list, as `/api/dashboard?stale=1` sends it.
#[derive(Clone, Debug, PartialEq)]
pub struct StaleList {
    pub text: Rc<str>,
    pub saved_at_ms: f64,
}

/// The list content of a board: all of it but the time. `summary` keeps the list from being empty.
pub(crate) fn content_text(board: &Board) -> String {
    content_with(board, "{}")
}

fn content_with(board: &Board, summary: &str) -> String {
    // The time is the first field of a board, and a number or `null`.
    let json = board.to_json();
    let fields = json.split_once(',').map_or("}", |(_, fields)| fields);
    format!("{{{},\"summary\":{summary}}}", &fields[..fields.len() - 1])
}

/// The content of the saved last list: the same list text, without member rows, their pins, or their messages. The live board has no summary counts, so
/// the saved list gets counts of the local rows only.
fn saved_text(board: &Board) -> String {
    let is_saved = |fields: &serde_json::Map<String, Value>| {
        !fields.get(key::REMOTE).is_some_and(js::truthy) && fields.get(key::PROVIDER) != Some(&DUET.into())
    };
    let mut threads: Vec<_> =
        board.threads.iter().filter(|row| is_saved(&row.fields)).map(|row| row.spread()).collect();
    let (mut needs, mut working, mut total) = (0, 0, 0);
    for row in threads.iter().filter(|row| !row.fields.get(key::ARCHIVED).is_some_and(js::truthy)) {
        total += 1;
        needs += i32::from(row.flag(key::PENDING));
        working += i32::from(row.text(key::STATE) == "working");
    }
    for row in &mut threads {
        LIVE_KEYS.into_iter().for_each(|key| row.remove(key));
    }
    let ids: HashSet<&str> = threads.iter().map(|row| row.text(key::ID)).collect();
    let is_local = |id: &str| ids.contains(id);
    let messages = board.messages.iter().filter(|message| is_local(&message.from) && is_local(&message.to));
    let messages = messages.cloned().collect();
    let pins = board.pinned_order.as_ref();
    let list = Board {
        generated_at_ms: 0.0,
        providers: board.providers.clone(),
        messages,
        pinned_order: pins.map(|pins| pins.iter().filter(|id| !id.starts_with("m:")).cloned().collect()),
        refresh_interval_ms: board
            .hidden
            .local_refresh_interval_ms
            .filter(|interval| *interval != 0)
            .unwrap_or(board.refresh_interval_ms),
        persistent_unread: board.persistent_unread,
        sources_revision: board.sources_revision.clone(),
        threads,
        ..Board::default()
    };
    content_with(&list, &js::stringify(&json!({ "needs": needs, "working": working, "total": total })))
}

/// `saved_text` for a valid list of a file, which has no member rows. It keeps a lone surrogate, as the rest of the file.
fn without_duet_rows(mut list: Lossless) -> Lossless {
    let field = |item: &Lossless, key: &str| item.get(key).map_or(Value::Null, Lossless::to_value);
    let mut ids = Vec::new();
    let (mut needs, mut working, mut total) = (0, 0, 0);
    let Lossless::Object(fields) = &mut list else { return list };
    if let Some(Lossless::Array(rows)) = fields.get_mut(&Units::from("threads")) {
        rows.retain(|row| field(row, key::PROVIDER) != DUET);
        for row in rows {
            if !js::truthy(&field(row, key::ARCHIVED)) {
                total += 1;
                needs += i32::from(field(row, key::PENDING) == true);
                working += i32::from(field(row, key::STATE) == "working");
            }
            ids.extend(row.get(key::ID).cloned());
            if let Lossless::Object(row) = row {
                row.retain(|key, _| !LIVE_KEYS.iter().any(|live_key| *key == Units::from(*live_key)));
            }
        }
    }
    if let Some(Lossless::Array(messages)) = fields.get_mut(&Units::from("messages")) {
        let is_local = |id: Option<&Lossless>| id.is_some_and(|id| ids.contains(id));
        messages.retain(|message| is_local(message.get("from")) && is_local(message.get("to")));
    }
    if let Some(Lossless::Array(pins)) = fields.get_mut(&Units::from("pinnedOrder")) {
        pins.retain(|id| !id.to_value().as_str().is_some_and(|id| id.starts_with("m:")));
    }
    fields.insert("summary".into(), json!({ "needs": needs, "working": working, "total": total }).into());
    list
}

fn hash_of(text: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(text))
}

/// A folder of this user with exactly the mode 0700. Windows has no mode bits and no user ID for the file.
fn is_private_folder(info: &Metadata) -> bool {
    info.is_dir() && has_mode(info, 0o700)
}

fn is_private_file(info: &Metadata) -> bool {
    info.is_file() && has_mode(info, 0o600)
}

fn has_mode(info: &Metadata, mode: u32) -> bool {
    cfg!(windows) || (owned(info, Platform::CURRENT) && safe_file::mode(info) == mode)
}

fn is_whole_from(value: Option<&Value>, least: f64) -> bool {
    let is_whole = |number: f64| number.fract() == 0.0 && (least..=MAX_SAFE_INTEGER).contains(&number);
    value.and_then(Value::as_f64).is_some_and(is_whole)
}

/// `plainObject`: `js::is_object` is also true for an array.
fn is_plain_object(value: &Value) -> bool {
    js::is_object(value) && !value.is_array()
}

fn is_valid_list(list: &Value) -> bool {
    let Some(fields) = Some(list).filter(|list| is_plain_object(list)).and_then(Value::as_object) else { return false };
    let is_row = |row: &Value| {
        is_plain_object(row)
            && row["id"].is_string()
            && !js::truthy(&row["remote"])
            && ["questionText", "question", "approval"].iter().all(|key| row.get(key).is_none())
    };
    let is_provider =
        |provider: &Value| is_plain_object(provider) && provider.get("message").is_none_or(Value::is_string);
    // `None` for a field that is not there.
    let each = |key: &str, is_valid: &dyn Fn(&Value) -> bool| {
        fields.get(key).map(|items| items.as_array().is_some_and(|items| items.iter().all(is_valid)))
    };
    let optional = |key: &str, is_valid: &dyn Fn(&Value) -> bool| fields.get(key).is_none_or(is_valid);
    let has_counts = |summary: &Value| {
        is_plain_object(summary)
            && summary.as_object().is_some_and(|summary| summary.len() == SUMMARY_KEYS.len())
            && SUMMARY_KEYS.iter().all(|key| is_whole_from(summary.get(key), 0.0))
    };
    fields.keys().all(|key| LIST_KEYS.contains(&&**key))
        && each("threads", &is_row) == Some(true)
        && fields.get("summary").is_some_and(has_counts)
        && each("providers", &is_provider) != Some(false)
        && each("messages", &is_plain_object) != Some(false)
        && each("pinnedOrder", &Value::is_string) != Some(false)
        && optional("refreshIntervalMs", &|value| value.as_f64().is_some_and(|value| value > 0.0))
        && optional("persistentUnread", &Value::is_boolean)
        && optional("sourcesRevision", &|value| value.is_null() || value.is_string())
}

/// A valid file.
struct SavedRecord {
    machine_id: String,
    sources_revision: Option<String>,
    saved_at_ms: f64,
    /// The text of the list as it is in the file.
    text: String,
    /// The text without the Duet rows, when it has one.
    text_without_duet: Option<String>,
}

/// `None` for a file that is missing, damaged, not private, or too large.
fn read_record(file: &str) -> Option<SavedRecord> {
    if !is_private_folder(&uninterrupted(|| fs::symlink_metadata(dirname(file))).ok()?) {
        return None;
    }
    let info = uninterrupted(|| fs::symlink_metadata(file)).ok()?;
    if !is_private_file(&info) || info.len() > MAX_BYTES {
        return None;
    }
    // A path that was replaced by a symlink after the check is not read, and a pipe cannot make the start wait.
    let handle = open_no_follow(file, Platform::CURRENT).ok()?;
    let opened = uninterrupted(|| handle.metadata()).ok()?;
    if !is_private_file(&opened) || opened.len() != info.len() {
        return None;
    }
    let mut bytes = Vec::with_capacity(info.len() as usize + 1);
    handle.take(info.len() + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != info.len() {
        return None;
    }
    let mut record = js::read_lossless(&String::from_utf8_lossy(&bytes)).ok()?;
    let value = record.to_value();
    let machine_id = value.get("machineId")?.as_str().filter(|id| !id.is_empty())?.to_owned();
    let is_valid = js::is_object(&value)
        && value.get("version").and_then(Value::as_f64) == Some(VERSION as f64)
        && is_whole_from(value.get("savedAtMs"), 1.0)
        && value.get("sourcesRevision").is_some_and(|revision| value["list"].get("sourcesRevision") == Some(revision))
        && is_valid_list(&value["list"]);
    if !is_valid {
        return None;
    }
    // The text keeps a lone surrogate of a title, as in the file.
    let Lossless::Object(fields) = &mut record else { return None };
    let list = fields.swap_remove(&Units::from("list"))?;
    let text = js::stringify_lossless(&list);
    let has_duet = value["list"]["threads"].as_array()?.iter().any(|row| row["provider"] == DUET);
    let text_without_duet = has_duet.then(|| js::stringify_lossless(&without_duet_rows(list)));
    Some(SavedRecord {
        machine_id,
        sources_revision: value["sourcesRevision"].as_str().map(str::to_owned),
        saved_at_ms: value["savedAtMs"].as_f64()?,
        text,
        text_without_duet,
    })
}

/// Writes one list. The folder is 0700 and the file 0600; the content goes to a temporary file that a rename replaces, so a reader sees one complete
/// list. `false`: the folder is not one of this user.
fn write_record(file: &str, text: &str) -> io::Result<bool> {
    let folder = dirname(file);
    create_private_dir(folder)?;
    let info = uninterrupted(|| fs::symlink_metadata(folder))?;
    if !is_private_folder(&info) {
        if !info.is_dir() || cfg!(windows) || !owned(&info, Platform::CURRENT) {
            return Ok(false);
        }
        set_mode(folder, 0o700)?;
    }
    let temporary = format!("{file}.{}.{}.tmp", std::process::id(), random_hex(8));
    TemporaryFile::create(temporary, 0o600, |handle| handle.write_all(text.as_bytes()))?.rename_to(file)?;
    Ok(true)
}

struct State {
    /// The read of the file at the start.
    startup: Option<Shared<()>>,
    /// The list of the file. It never comes back after the first good scan.
    list: Option<StaleList>,
    has_fresh_list: bool,
    is_closed: bool,
    is_saving: bool,
    last_hash: String,
    last_write_at_ms: f64,
}

/// The saved list of one engine.
pub(crate) struct SavedList {
    /// Empty: nothing is read or written.
    file: String,
    machine_id: Rc<dyn Fn() -> String>,
    sources_revision: ReadRevision,
    now: Clock,
    state: RefCell<State>,
}

impl SavedList {
    pub(crate) fn new(
        file: String,
        machine_id: Rc<dyn Fn() -> String>,
        sources_revision: ReadRevision,
        now: Clock,
    ) -> Rc<Self> {
        let state = State {
            startup: None,
            list: None,
            has_fresh_list: false,
            is_closed: false,
            is_saving: false,
            last_hash: String::new(),
            last_write_at_ms: f64::NEG_INFINITY,
        };
        Rc::new(Self { file, machine_id, sources_revision, now, state: RefCell::new(state) })
    }

    fn now_ms(&self) -> f64 {
        (self.now)() as f64
    }

    /// Reads the file.
    pub(crate) fn start(self: &Rc<Self>) {
        if self.file.is_empty() {
            return;
        }
        let saved = self.clone();
        let startup = Shared::spawn(async move {
            // An error is no saved list.
            let _ = saved.load().await;
        });
        self.state.borrow_mut().startup = Some(startup);
    }

    async fn load(&self) -> Result<(), LoadError> {
        let file = self.file.clone();
        let record = spawn_blocking(move || read_record(&file)).await.unwrap_or_default();
        let revision = (self.sources_revision)().await?;
        let Some(record) = record else { return Ok(()) };
        if record.machine_id != (self.machine_id)() || record.sources_revision != revision {
            return Ok(());
        }
        let now_ms = self.now_ms();
        let mut state = self.state.borrow_mut();
        state.last_write_at_ms = now_ms.min(record.saved_at_ms);
        state.last_hash = hash_of(&record.text);
        if !state.has_fresh_list && !state.is_closed {
            let text = record.text_without_duet.unwrap_or(record.text).into();
            state.list = Some(StaleList { text, saved_at_ms: record.saved_at_ms });
        }
        Ok(())
    }

    /// The list of the file until the first good scan. It waits for the read of the file.
    pub(crate) async fn stale(&self) -> Option<StaleList> {
        let startup = {
            let state = self.state.borrow();
            state.startup.clone().filter(|_| !state.has_fresh_list)
        };
        startup?.wait().await;
        let state = self.state.borrow();
        state.list.clone().filter(|_| !state.has_fresh_list && !state.is_closed)
    }

    /// A scan ended with this board: it takes the place of the list of the file, and goes to the disk.
    pub(crate) fn save(self: &Rc<Self>, board: &SharedBoard) {
        {
            let mut state = self.state.borrow_mut();
            state.has_fresh_list = true;
            state.list = None;
        }
        if self.file.is_empty() || !self.can_write() || self.state.borrow().is_saving {
            return;
        }
        let machine_id = (self.machine_id)();
        if machine_id.is_empty() {
            return;
        }
        self.state.borrow_mut().is_saving = true;
        let (saved, board) = (self.clone(), board.clone());
        // Do the work after the scan and its clients can use the fresh list. Never make a scan wait on this file.
        spawn_local(async move {
            yield_now().await;
            // An error is silent, and the next try waits 30 s.
            let _ = saved.write(&board, &machine_id).await;
            saved.state.borrow_mut().is_saving = false;
        });
    }

    /// At most one write in 30 s, counted from the start of the last one.
    fn can_write(&self) -> bool {
        let state = self.state.borrow();
        !state.is_closed && self.now_ms() - state.last_write_at_ms >= WRITE_MS
    }

    async fn write(&self, board: &SharedBoard, machine_id: &str) -> Result<(), LoadError> {
        let startup = self.state.borrow().startup.clone();
        if let Some(startup) = startup {
            startup.wait().await;
        }
        // The revision that the scan used; without one on the list, the revision now.
        let of_board = board.borrow().sources_revision.clone().flatten();
        let sources_revision = match of_board {
            Some(revision) => Some(revision),
            None => (self.sources_revision)().await?,
        };
        let saved_at_ms = self.now_ms();
        if !self.can_write() {
            return Ok(());
        }
        let text = saved_text(&board.borrow());
        if text.len() as u64 > MAX_BYTES {
            return Ok(());
        }
        let hash = hash_of(&text);
        if hash == self.state.borrow().last_hash {
            return Ok(());
        }
        let header = js::stringify(&json!({
            "version": VERSION, "machineId": machine_id, "sourcesRevision": sources_revision, "savedAtMs": js::number(saved_at_ms),
        }));
        let record = format!("{},\"list\":{text}}}", &header[..header.len() - 1]);
        if record.len() as u64 > MAX_BYTES {
            return Ok(());
        }
        self.state.borrow_mut().last_write_at_ms = saved_at_ms;
        let file = self.file.clone();
        let is_written = spawn_blocking(move || write_record(&file, &record)).await.map_err(io::Error::other)??;
        if is_written {
            self.state.borrow_mut().last_hash = hash;
        }
        Ok(())
    }

    pub(crate) fn close(&self) {
        self.state.borrow_mut().is_closed = true;
    }
}
