//! One local queue per connector label. The CLI and the MCP server can update it at the same time.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use crate::connector_accounts::account_of;
use crate::data_cache::mtime_ms;
use crate::js;
use crate::platform::{Env, Platform};
use crate::platform_paths::state_dir;
use crate::process::error_code;
use crate::runtime_text::{self, SystemCall as _};
use crate::text::compact_inline_text;
use indexmap::IndexSet;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::config;
use super::store::{make_private, metadata, write_exclusive};

pub const MAX_INBOX_TEXT: usize = 8000;
pub const MAX_INBOX_FROM: usize = 100;
pub const MAX_INBOX_MESSAGES: usize = 100;
pub const INBOX_PAGE_SIZE: usize = 20;
pub const INBOX_DROP_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const MAX_DATE_MS: f64 = 8_640_000_000_000_000.0;

const FROM_ERROR: &str = "The sender name (from) needs 1 to 100 characters without control or format characters.";
const TEXT_ERROR: &str = "Message text needs 1 to 8000 characters. Only tabs and line breaks can be control characters. No format characters.";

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

fn failure(message: impl Into<String>) -> InboxError {
    InboxError { message: message.into(), code: String::new() }
}

pub fn connector_inbox_dir(env: &Env, platform: Platform, home: &str) -> String {
    config::join(platform, &state_dir(env, platform, home), "connector-inbox")
}

pub(super) fn has_bad_char(text: &str) -> bool {
    static BAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\u{2028}\u{2029}]").expect("a constant pattern"));
    BAD.is_match(text)
}

fn label_ok(label: &str) -> bool {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9-]{1,32}$").expect("a constant pattern"));
    PATTERN.is_match(label)
}

pub(crate) fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

/// The sender name and the text as the file has them.
fn message_fields(from: &str, text: &str) -> Result<(String, String), InboxError> {
    let from = compact_inline_text(from);
    if !(1..=MAX_INBOX_FROM).contains(&from.chars().count()) || has_bad_char(&from) {
        return Err(failure(FROM_ERROR));
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = js::trim(&text);
    if !(1..=MAX_INBOX_TEXT).contains(&text.chars().count()) || has_bad_char(&text.replace(['\t', '\n'], "")) {
        return Err(failure(TEXT_ERROR));
    }
    Ok((from, text.to_owned()))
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

/// One waiting message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InboxMessage {
    pub id: f64,
    pub at_ms: f64,
    pub from: String,
    pub text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Inbox {
    schema: u32,
    next_id: f64,
    messages: Vec<InboxMessage>,
}

fn load(file: &Path, label: &str) -> Result<Inbox, InboxError> {
    let raw = match runtime_text::read_text(file) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Inbox { schema: 1, next_id: 1.0, messages: Vec::new() });
        }
        Err(error) => return Err(error.into()),
    };
    parse_inbox(&raw).ok_or_else(|| failure(format!("The inbox file of \"{label}\" is not valid.")))
}

fn parse_inbox(raw: &str) -> Option<Inbox> {
    let inbox: Inbox = serde_json::from_value(js::parse(raw).ok()?).ok()?;
    let mut previous = 0.0;
    let are_good = inbox.messages.iter().all(|InboxMessage { id, at_ms, from, text }| {
        let is_next = *id > previous && *id < inbox.next_id;
        previous = *id;
        is_next
            && is_safe_integer(*id)
            && is_safe_integer(*at_ms)
            && at_ms.abs() <= MAX_DATE_MS
            && message_fields(from, text).is_ok_and(|fields| fields.0 == *from && fields.1 == *text)
    });
    let is_good = inbox.schema == 1
        && is_safe_integer(inbox.next_id)
        && inbox.next_id >= 1.0
        && inbox.messages.len() <= MAX_INBOX_MESSAGES
        && are_good;
    is_good.then_some(inbox)
}

fn save(file: &Path, inbox: &Inbox) -> Result<(), InboxError> {
    let text = format!("{}\n", js::stringify(inbox));
    Ok(write_exclusive(file, text.as_bytes(), false)?)
}

fn fresh(at_ms: f64, now_ms: f64) -> bool {
    now_ms - at_ms <= INBOX_DROP_MS
}

/// `from` absent (`None`) is `PC session`.
pub fn queue_inbox_message(
    dir: &Path,
    label: &str,
    from: Option<&str>,
    text: &str,
    now_ms: f64,
    wait: LockWait<'_>,
) -> Result<f64, InboxError> {
    let (from, text) = message_fields(from.unwrap_or("PC session"), text)?;
    with_lock(dir, label, wait, |file| {
        let mut inbox = load(file, label)?;
        inbox.messages.retain(|message| fresh(message.at_ms, now_ms));
        if inbox.messages.len() >= MAX_INBOX_MESSAGES {
            return Err(failure(format!(
                "The inbox of \"{label}\" is full ({MAX_INBOX_MESSAGES} messages). Wait until the account removes messages."
            )));
        }
        let id = inbox.next_id;
        inbox.next_id += 1.0;
        if !is_safe_integer(inbox.next_id) {
            return Err(failure("No more inbox message ids are available."));
        }
        inbox.messages.push(InboxMessage { id, at_ms: now_ms, from, text });
        save(file, &inbox)?;
        Ok(id)
    })
}

fn waiting(dir: &Path, label: &str, now_ms: f64) -> Result<Vec<InboxMessage>, InboxError> {
    let file = inbox_file(dir, label)?;
    Ok(load(&file, label)?.messages.into_iter().filter(|message| fresh(message.at_ms, now_ms)).collect())
}

pub fn read_inbox(dir: &Path, label: &str, now_ms: f64) -> Result<(Vec<InboxMessage>, usize), InboxError> {
    let mut waiting = waiting(dir, label, now_ms)?;
    let more = waiting.len().saturating_sub(INBOX_PAGE_SIZE);
    waiting.truncate(INBOX_PAGE_SIZE);
    Ok((waiting, more))
}

/// The newest waiting message and how many wait. It reads without the lock.
pub fn inbox_tail(dir: &Path, label: &str, now_ms: f64) -> Result<(Option<InboxMessage>, usize), InboxError> {
    let mut waiting = waiting(dir, label, now_ms)?;
    let count = waiting.len();
    Ok((waiting.pop(), count))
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
        let mut inbox = load(file, label)?;
        let saved = inbox.messages.len();
        inbox.messages.retain(|message| fresh(message.at_ms, now_ms));
        let active = inbox.messages.len();
        inbox.messages.retain(|message| message.id > through);
        let waiting = inbox.messages.len();
        if waiting != saved {
            save(file, &inbox)?;
        }
        Ok((active - waiting, waiting))
    })
}

pub fn remove_inbox(dir: &Path, label: &str, wait: LockWait<'_>) -> Result<(), InboxError> {
    with_lock(dir, label, wait, |file| Ok(runtime_text::remove_file(file)?))
}

/// Labels, waiting counts, and sender names. No message text and no secret. A bad config or a bad inbox counts as none.
pub fn connector_inbox_summary(env: &Env, platform: Platform, home: &str, now_ms: f64) -> Value {
    let dir = connector_inbox_dir(env, platform, home);
    let accounts = configured_accounts(env, platform, home).into_iter().map(|(label, app, title)| {
        let mut messages = waiting(Path::new(&dir), &label, now_ms).unwrap_or_default();
        messages.sort_by(|left, right| right.at_ms.total_cmp(&left.at_ms).then(right.id.total_cmp(&left.id)));
        let time_of = |message: Option<&InboxMessage>| message.map(|message| js::number(message.at_ms));
        let from: IndexSet<&str> = messages.iter().map(|message| &*message.from).collect();
        let account = account_of(&label, app.as_deref(), title.as_deref());
        json!({ "label": account.label, "app": account.app, "appName": account.app_name, "title": account.title,
            "waiting": messages.len(), "oldestAtMs": time_of(messages.last()), "newestAtMs": time_of(messages.first()),
            "from": from.into_iter().take(5).collect::<Vec<_>>() })
    });
    json!({ "accounts": accounts.collect::<Vec<_>>() })
}

fn configured_accounts(env: &Env, platform: Platform, home: &str) -> Vec<(String, Option<String>, Option<String>)> {
    let file = config::connector_path(env, platform, home);
    // A missing file and a read error are both no accounts. The caller cannot tell them apart.
    let Ok(raw) = runtime_text::read_text(&file) else { return Vec::new() };
    let value = js::parse(&raw).unwrap_or_default();
    if value["schema"] == 1 {
        return vec![("default".to_owned(), None, None)];
    }
    let Some(entries) = value["connectors"].as_object().filter(|_| value["schema"] == 2) else { return Vec::new() };
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let mut accounts: Vec<_> = entries
        .iter()
        .filter(|(label, entry)| label_ok(label) && js::truthy(entry))
        .map(|(label, entry)| (label.clone(), text(&entry["app"]), text(&entry["title"])))
        .collect();
    accounts.sort();
    accounts
}
