//! One local queue per connector label. The CLI and the MCP server can update it at the same time.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use crate::connector_accounts::account_of;
use crate::data_cache::mtime_ms;
use crate::js::{self, Lossless, Units};
use crate::platform::{Env, Platform};
use crate::platform_paths::state_dir;
use crate::process::error_code;
use crate::runtime_text::{self, SystemCall as _};
use regex::Regex;

use super::config::{self, field};
use super::store::{make_private, metadata, write_exclusive};

pub const MAX_INBOX_TEXT: usize = 8000;
pub const MAX_INBOX_FROM: usize = 100;
pub const MAX_INBOX_MESSAGES: usize = 100;
pub const INBOX_PAGE_SIZE: usize = 20;
pub const INBOX_DROP_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const MAX_DATE_MS: f64 = 8_640_000_000_000_000.0;

const FROM_ERROR: &str = "The sender name (from) needs 1 to 100 characters without control or format characters.";
const TEXT_ERROR: &str = "Message text needs 1 to 8000 characters. Only tabs and line breaks can be control characters. No format characters.";

/// A string, or a value that is not a string (`null`, a number). `None` is an absent `from`, which is `PC session`.
#[derive(Clone, Copy)]
pub enum Field<'a> {
    Text(&'a str),
    /// UTF-16 units, so a lone surrogate is saved as itself.
    Units(&'a [u16]),
    NotString,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxError {
    pub message: String,
    /// `error.code`: empty for a text of ASB.
    pub code: String,
}

impl From<io::Error> for InboxError {
    fn from(error: io::Error) -> Self {
        Self { message: error.to_string(), code: error_code(&error) }
    }
}

impl std::fmt::Display for InboxError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for InboxError {}

fn units_of(field: Field<'_>) -> Units {
    match field {
        Field::Text(text) => Units::from(text),
        Field::Units(units) => Units::from(units.to_vec()),
        Field::NotString => Units::from(Vec::new()),
    }
}

fn failure(message: impl Into<String>) -> InboxError {
    InboxError { message: message.into(), code: String::new() }
}

pub fn connector_inbox_dir(env: &Env, platform: Platform, home: &str) -> String {
    config::join(platform, &state_dir(env, platform, home), "connector-inbox")
}

fn bad_char(units: &[u16]) -> bool {
    static BAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\u{2028}\u{2029}]").expect("a constant pattern"));
    BAD.is_match(&String::from_utf16_lossy(units))
}

fn label_ok(label: &str) -> bool {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9-]{1,32}$").expect("a constant pattern"));
    PATTERN.is_match(label)
}

pub(crate) fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

pub(super) fn code_points(units: &[u16]) -> usize {
    char::decode_utf16(units.iter().copied()).count()
}

fn push_char(out: &mut Vec<u16>, char: char) {
    let mut buf = [0; 2];
    let written = char.encode_utf16(&mut buf);
    out.extend_from_slice(written);
}

pub(super) fn collapse(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut in_space = false;
    for item in char::decode_utf16(units.iter().copied()) {
        match item {
            Ok(char) if js::is_white_space(char) => {
                if !in_space {
                    out.push(u32::from(' ') as u16);
                }
                in_space = true;
            }
            Ok(char) => {
                push_char(&mut out, char);
                in_space = false;
            }
            Err(error) => {
                out.push(error.unpaired_surrogate());
                in_space = false;
            }
        }
    }
    out
}

fn newlines(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut at = 0;
    while at < units.len() {
        if units[at] == u32::from('\r') as u16 {
            out.push(u32::from('\n') as u16);
            at += 1;
            if units.get(at) == Some(&(u32::from('\n') as u16)) {
                at += 1;
            }
        } else {
            out.push(units[at]);
            at += 1;
        }
    }
    out
}

/// `messageFields`. Units, so a lone surrogate still compares equal to the text that was saved.
pub fn message_fields(from: Option<&[u16]>, text: Option<&[u16]>) -> Result<(Units, Units), InboxError> {
    let from = Units::from(collapse(from.unwrap_or_default())).trim();
    if from.is_empty() || code_points(from.as_slice()) > MAX_INBOX_FROM || bad_char(from.as_slice()) {
        return Err(failure(FROM_ERROR));
    }
    let text = Units::from(newlines(text.unwrap_or_default())).trim();
    let checked: Vec<u16> = text.as_slice().iter().copied().filter(|unit| !matches!(*unit, 9 | 10)).collect();
    if text.is_empty() || code_points(text.as_slice()) > MAX_INBOX_TEXT || bad_char(&checked) {
        return Err(failure(TEXT_ERROR));
    }
    Ok((from, text))
}

pub fn fields_of(from: Field<'_>, text: Field<'_>) -> Result<(Units, Units), InboxError> {
    let from = units_of(from);
    let text = units_of(text);
    message_fields(Some(from.as_slice()), Some(text.as_slice()))
}

#[derive(Clone, Copy)]
pub struct LockWait<'a> {
    pub now_ms: &'a dyn Fn() -> f64,
    /// One step of 25 ms, on the caller's thread.
    pub sleep: &'a dyn Fn(),
    pub limit_ms: f64,
}

impl<'a> LockWait<'a> {
    /// Real time and a thread sleep. Call it from `spawn_blocking`, not from the engine runtime thread.
    pub fn blocking(limit_ms: f64) -> Self {
        Self { now_ms: &now_ms, sleep: &sleep_step, limit_ms }
    }
}

fn sleep_step() {
    std::thread::sleep(Duration::from_millis(25));
}

fn now_ms() -> f64 {
    js::now_ms() as f64
}

fn inbox_file(dir: &Path, label: &str) -> Result<PathBuf, InboxError> {
    if !label_ok(label) {
        return Err(failure("Invalid connector label."));
    }
    Ok(dir.join(format!("{label}.json")))
}

fn create_lock(lock: &Path) -> io::Result<()> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    builder.create(lock).with_path("mkdir", lock)
}

/// The same directory lock as 1.26.0 (`<label>.lock`, mode 0700): 25 ms steps, a 2 s limit, and a lock older than 10 s
/// goes one time.
pub fn with_lock<T>(
    dir: &Path,
    label: &str,
    wait: LockWait<'_>,
    action: impl FnOnce(&Path) -> Result<T, InboxError>,
) -> Result<T, InboxError> {
    let file = inbox_file(dir, label)?;
    make_private(dir)?;
    let lock = dir.join(format!("{label}.lock"));
    let deadline = (wait.now_ms)() + wait.limit_ms;
    let mut removed_stale = false;
    loop {
        match create_lock(&lock) {
            Ok(()) => break,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            // Windows, while another sender removes the folder. In 1.26.0, the send fails here.
            Err(error)
                if cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied && (wait.now_ms)() < deadline => {}
            Err(error) => return Err(error.into()),
        }
        if (wait.now_ms)() >= deadline {
            return Err(failure("The inbox is busy. Try again."));
        }
        if !removed_stale {
            // Another sender can remove the same old lock first. Then there is nothing to remove, and this one waits.
            let removed = metadata(&lock).and_then(|info| {
                let is_stale = (wait.now_ms)() - mtime_ms(&info) > 10_000.0;
                if is_stale {
                    runtime_text::uninterrupted(|| fs::remove_dir(&lock)).with_path("rmdir", &lock)?;
                }
                Ok(is_stale)
            });
            match removed {
                Ok(true) => {
                    removed_stale = true;
                    continue;
                }
                Ok(false) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                // Windows, while another sender removes the folder: Node.js gives ENOENT there.
                Err(error) if cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied => {}
                Err(error) => return Err(error.into()),
            }
        }
        (wait.sleep)();
    }
    let result = action(&file);
    runtime_text::uninterrupted(|| fs::remove_dir(&lock)).with_path("rmdir", &lock)?;
    result
}

#[derive(Clone)]
struct Message {
    id: f64,
    at_ms: f64,
    from: Units,
    text: Units,
}

struct Loaded {
    value: Lossless,
    next_id: f64,
    messages: Vec<Message>,
}

fn as_units(value: &Lossless) -> Option<&Units> {
    match value {
        Lossless::String(units) => Some(units),
        _ => None,
    }
}

fn as_number(value: &Lossless) -> Option<f64> {
    match value {
        Lossless::Number(value) => Some(*value),
        _ => None,
    }
}

fn object(entries: &[(&str, Lossless)]) -> Lossless {
    Lossless::Object(entries.iter().map(|(key, value)| (Units::from(*key), value.clone())).collect())
}

fn empty_inbox() -> Lossless {
    object(&[
        ("schema", Lossless::Number(1.0)),
        ("nextId", Lossless::Number(1.0)),
        ("messages", Lossless::Array(Vec::new())),
    ])
}

fn load(file: &Path, label: &str) -> Result<Loaded, InboxError> {
    let raw = match runtime_text::read_text(file) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Loaded { value: empty_inbox(), next_id: 1.0, messages: Vec::new() });
        }
        Err(error) => return Err(error.into()),
    };
    parse_inbox(&raw).map_err(|_| failure(format!("The inbox file of \"{label}\" is not valid.")))
}

fn parse_inbox(raw: &str) -> Result<Loaded, ()> {
    let value = js::parse_lossless(raw).map_err(|_| ())?;
    let Lossless::Object(map) = &value else { return Err(()) };
    if map.len() != 3 || as_number(field(map, "schema").ok_or(())?).ok_or(())? != 1.0 {
        return Err(());
    }
    let next_id = as_number(field(map, "nextId").ok_or(())?).ok_or(())?;
    if !is_safe_integer(next_id) || next_id < 1.0 {
        return Err(());
    }
    let Lossless::Array(items) = field(map, "messages").ok_or(())? else { return Err(()) };
    if items.len() > MAX_INBOX_MESSAGES {
        return Err(());
    }
    let mut messages = Vec::with_capacity(items.len());
    let mut previous = 0.0;
    for message in items {
        let Lossless::Object(fields) = message else { return Err(()) };
        if fields.len() != 4 {
            return Err(());
        }
        let id = as_number(field(fields, "id").ok_or(())?).ok_or(())?;
        let at_ms = as_number(field(fields, "atMs").ok_or(())?).ok_or(())?;
        let from = as_units(field(fields, "from").ok_or(())?).ok_or(())?;
        let text = as_units(field(fields, "text").ok_or(())?).ok_or(())?;
        let (clean_from, clean_text) = message_fields(Some(from.as_slice()), Some(text.as_slice())).map_err(|_| ())?;
        if !is_safe_integer(id)
            || id <= previous
            || id >= next_id
            || !is_safe_integer(at_ms)
            || at_ms.abs() > MAX_DATE_MS
            || clean_from != *from
            || clean_text != *text
        {
            return Err(());
        }
        previous = id;
        messages.push(Message { id, at_ms, from: from.clone(), text: text.clone() });
    }
    Ok(Loaded { value, next_id, messages })
}

fn save(file: &Path, inbox: &Lossless) -> Result<(), InboxError> {
    let text = format!("{}\n", js::stringify_lossless(inbox));
    Ok(write_exclusive(file, text.as_bytes(), false)?)
}

fn fresh(at_ms: f64, now_ms: f64) -> bool {
    now_ms - at_ms <= INBOX_DROP_MS
}

/// Leaves out each saved message that is not in `kept`, and adds the new one. The others stay as they are in the file.
fn write_messages(value: &mut Lossless, kept: &[Message], new: Option<Lossless>) {
    let Lossless::Object(map) = value else { return };
    let Some(Lossless::Array(items)) = map.get_mut(&Units::from("messages")) else { return };
    items.retain(|item| kept.iter().any(|message| item.get("id") == Some(&Lossless::Number(message.id))));
    items.extend(new);
}

/// `from` absent (`None`) is `PC session`.
pub fn queue_inbox_message(
    dir: &Path,
    label: &str,
    from: Option<Field<'_>>,
    text: Field<'_>,
    now_ms: f64,
    wait: LockWait<'_>,
) -> Result<f64, InboxError> {
    let from = match from {
        None => Units::from("PC session"),
        Some(field) => units_of(field),
    };
    let text = units_of(text);
    let (from, text) = message_fields(Some(from.as_slice()), Some(text.as_slice()))?;
    with_lock(dir, label, wait, |file| {
        let mut loaded = load(file, label)?;
        loaded.messages.retain(|message| fresh(message.at_ms, now_ms));
        let kept = &loaded.messages;
        if kept.len() >= MAX_INBOX_MESSAGES {
            return Err(failure(format!(
                "The inbox of \"{label}\" is full ({MAX_INBOX_MESSAGES} messages). Wait until the account removes messages."
            )));
        }
        if !is_safe_integer(loaded.next_id + 1.0) {
            return Err(failure("No more inbox message ids are available."));
        }
        let id = loaded.next_id;
        if let Lossless::Object(map) = &mut loaded.value {
            map.insert(Units::from("nextId"), Lossless::Number(id + 1.0));
        }
        let new = object(&[
            ("id", Lossless::Number(id)),
            ("atMs", Lossless::Number(now_ms)),
            ("from", Lossless::String(from)),
            ("text", Lossless::String(text)),
        ]);
        write_messages(&mut loaded.value, kept, Some(new));
        save(file, &loaded.value)?;
        Ok(id)
    })
}

fn waiting(dir: &Path, label: &str, now_ms: f64) -> Result<Vec<Message>, InboxError> {
    let file = inbox_file(dir, label)?;
    Ok(load(&file, label)?.messages.into_iter().filter(|message| fresh(message.at_ms, now_ms)).collect())
}

/// One waiting message. `from` and `text` keep a lone surrogate.
#[derive(Clone, Debug, PartialEq)]
pub struct InboxMessage {
    pub id: f64,
    pub at_ms: f64,
    pub from: Units,
    pub text: Units,
}

fn shown(message: &Message) -> InboxMessage {
    InboxMessage { id: message.id, at_ms: message.at_ms, from: message.from.clone(), text: message.text.clone() }
}

pub fn read_inbox(dir: &Path, label: &str, now_ms: f64) -> Result<(Vec<InboxMessage>, usize), InboxError> {
    let waiting = waiting(dir, label, now_ms)?;
    let more = waiting.len().saturating_sub(INBOX_PAGE_SIZE);
    Ok((waiting.iter().take(INBOX_PAGE_SIZE).map(shown).collect(), more))
}

/// The newest waiting message and how many wait. It reads without the lock.
pub fn inbox_tail(dir: &Path, label: &str, now_ms: f64) -> Result<(Option<InboxMessage>, usize), InboxError> {
    let waiting = waiting(dir, label, now_ms)?;
    let count = waiting.len();
    Ok((waiting.last().map(shown), count))
}

pub fn ack_inbox(
    dir: &Path,
    label: &str,
    through: f64,
    now_ms: f64,
    wait: LockWait<'_>,
) -> Result<(usize, usize), InboxError> {
    if !is_safe_integer(through) || through < 0.0 {
        return Err(failure("through must be a safe integer of 0 or more."));
    }
    with_lock(dir, label, wait, |file| {
        let mut loaded = load(file, label)?;
        let active: Vec<Message> =
            loaded.messages.iter().filter(|message| fresh(message.at_ms, now_ms)).cloned().collect();
        let waiting: Vec<Message> = active.iter().filter(|message| message.id > through).cloned().collect();
        let removed = active.len() - waiting.len();
        if waiting.len() != loaded.messages.len() {
            write_messages(&mut loaded.value, &waiting, None);
            save(file, &loaded.value)?;
        }
        Ok((removed, waiting.len()))
    })
}

pub fn remove_inbox(dir: &Path, label: &str, wait: LockWait<'_>) -> Result<(), InboxError> {
    with_lock(dir, label, wait, |file| Ok(runtime_text::remove_file(file)?))
}

fn truthy_entry(value: &Lossless) -> bool {
    match value {
        Lossless::Null | Lossless::Bool(false) => false,
        Lossless::String(units) => !units.is_empty(),
        Lossless::Number(number) => *number != 0.0 && !number.is_nan(),
        Lossless::Bool(true) | Lossless::Array(_) | Lossless::Object(_) => true,
    }
}

/// Labels, waiting counts, and sender names. No message text and no secret. A bad config or a bad inbox counts as none.
pub fn connector_inbox_summary(env: &Env, platform: Platform, home: &str, now_ms: f64) -> Lossless {
    let accounts = configured_accounts(env, platform, home);
    let dir = connector_inbox_dir(env, platform, home);
    let accounts: Vec<Lossless> = accounts
        .into_iter()
        .map(|(label, app, title)| {
            let messages = waiting(Path::new(&dir), &label, now_ms).unwrap_or_default();
            let mut ranked = messages.clone();
            ranked.sort_by(|left, right| js_desc(right.at_ms, left.at_ms).then_with(|| js_desc(right.id, left.id)));
            let mut from = Vec::new();
            for message in &ranked {
                if !from.iter().any(|name: &Units| name == &message.from) {
                    from.push(message.from.clone());
                }
            }
            from.truncate(5);
            let account = account_of(&label, app.as_deref(), title.as_deref());
            let number = |value: Option<f64>| value.map(Lossless::Number).unwrap_or(Lossless::Null);
            object(&[
                ("label", Lossless::String(Units::from(account.label.as_str()))),
                ("app", Lossless::String(Units::from(account.app))),
                ("appName", Lossless::String(Units::from(account.app_name))),
                ("title", Lossless::String(Units::from(account.title.as_str()))),
                ("waiting", Lossless::Number(messages.len() as f64)),
                ("oldestAtMs", number(ranked.last().map(|message| message.at_ms))),
                ("newestAtMs", number(ranked.first().map(|message| message.at_ms))),
                ("from", Lossless::Array(from.into_iter().map(Lossless::String).collect())),
            ])
        })
        .collect();
    object(&[("accounts", Lossless::Array(accounts))])
}

/// `b - a` as the sort of the baseline does it, so a difference that is not exact stays in the same place.
fn js_desc(left: f64, right: f64) -> std::cmp::Ordering {
    let difference = left - right;
    if difference < 0.0 {
        std::cmp::Ordering::Less
    } else if difference > 0.0 {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

fn configured_accounts(env: &Env, platform: Platform, home: &str) -> Vec<(String, Option<String>, Option<String>)> {
    let file = config::connector_path(env, platform, home);
    // A missing file and a read error are both no accounts. The caller cannot tell them apart.
    let Ok(raw) = runtime_text::read_text(&file) else { return Vec::new() };
    let Ok(value) = js::parse_lossless(&raw) else { return Vec::new() };
    let Lossless::Object(map) = &value else { return Vec::new() };
    if as_number(field(map, "schema").unwrap_or(&Lossless::Null)) == Some(1.0) {
        return vec![("default".to_owned(), None, None)];
    }
    if as_number(field(map, "schema").unwrap_or(&Lossless::Null)) != Some(2.0) {
        return Vec::new();
    }
    let Some(Lossless::Object(entries)) = field(map, "connectors") else { return Vec::new() };
    let mut labels: Vec<(String, Option<String>, Option<String>)> = entries
        .iter()
        .filter(|(_, entry)| truthy_entry(entry))
        .filter_map(|(label, entry)| {
            let label = label.to_string_lossy();
            label_ok(&label).then(|| {
                let (app, title) = entry_text(entry);
                (label, app, title)
            })
        })
        .collect();
    labels.sort_by(|left, right| js::utf16_compare(&left.0, &right.0));
    labels
}

fn entry_text(value: &Lossless) -> (Option<String>, Option<String>) {
    let Lossless::Object(map) = value else { return (None, None) };
    let text = |name: &str| field(map, name).and_then(as_units).map(|units| units.to_string_lossy());
    (text("app"), text("title"))
}
