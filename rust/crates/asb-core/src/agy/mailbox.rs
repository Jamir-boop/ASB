//! The mailbox of a session: the Bridge puts one message file there, and the Stop hook of the app takes it (`src/agy-mailbox.mjs`).
//! The file names, modes, and steps are a protocol with ASB Bridge, also with the one of an older ASB.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::sync::LazyLock;

use regex::Regex;

use super::request::screen_text;
use super::screen::pattern;
use crate::data_cache::mtime_ms;
use crate::js::{self, Lossless, Units};
use crate::path;
use crate::platform::{Env, Platform, env_text};
use crate::process::random_uuid;
use crate::references::is_uuid;
use crate::runtime_text::uninterrupted;
use crate::safe_file::{TemporaryFile, close_file, mode, open_record, owned};

/// Space for 6000 UTF-8 code points and the JSON wrapper.
const MAX_BYTES: u64 = 24 * 1024;
pub const AGY_MAILBOX_TTL_MS: f64 = 60.0 * 60_000.0;
/// The one size rule of a framed agy message: a full phone message (4000 code points, files, and the Bridge header) fits.
pub const AGY_TEXT_MAX_CHARS: usize = 6000;
pub const AGY_TEXT_MAX_LINES: usize = 60;

/// A control character except tab and newline.
fn is_bad_control(char: char) -> bool {
    char.is_control() && !matches!(char, '\t' | '\n')
}

pub fn safe_agy_text(text: &str) -> bool {
    !text.is_empty()
        && text.chars().count() <= AGY_TEXT_MAX_CHARS
        && text.split('\n').count() <= AGY_TEXT_MAX_LINES
        && !text.contains(is_bad_control)
}

/// The text of a message to agy, typeable and storable: CR and CRLF become LF, every control character except tab and newline (including ESC)
/// is removed. A peer message that starts with /, !, or ? gets a plain first line so it cannot open an agy command, shell input, or the help
/// overlay; authenticated phone input is typed unchanged after cleanup.
pub fn typed_agy_text(text: &str, phone: bool) -> String {
    static COMMAND: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*[/!?]"));
    let text = text.replace("\r\n", "\n").replace('\r', "\n").replace(is_bad_control, "");
    if !phone && COMMAND.is_match(&text) { format!("Message:\n{text}") } else { text }
}

pub(crate) fn runtime_mailbox(env: &Env, name: &str) -> Option<String> {
    let runtime = env_text(env, "XDG_RUNTIME_DIR");
    path::is_absolute(runtime).then(|| path::join(&[runtime, name]))
}

pub fn agy_mailbox_dir(env: &Env) -> Option<String> {
    runtime_mailbox(env, "asb-agy-mailbox")
}

/// A folder of this user with mode 0700; never on Windows.
pub fn private_agy_mailbox(dir: &str) -> bool {
    uninterrupted(|| fs::symlink_metadata(dir))
        .is_ok_and(|info| info.is_dir() && owned(&info, Platform::CURRENT) && mode(&info) == 0o700)
}

#[derive(Clone, Debug, PartialEq)]
pub struct MailboxFile {
    pub text: String,
    /// The last change in Unix milliseconds.
    pub at_ms: f64,
}

/// A small regular file of this user with mode 0600, not through a link; never on Windows.
pub fn read_agy_mailbox_file(file: &str) -> Option<MailboxFile> {
    let (handle, size) = open_record(file, Platform::CURRENT, MAX_BYTES, None)?;
    let info = uninterrupted(|| handle.metadata()).ok()?;
    if mode(&info) != 0o600 {
        return None;
    }
    let mut data = Vec::new();
    handle.take(MAX_BYTES + 1).read_to_end(&mut data).ok()?;
    let text = String::from_utf8_lossy(&data).into_owned();
    (data.len() as u64 == size).then(|| MailboxFile { text, at_ms: mtime_ms(&info) })
}

/// What a Stop hook says of its session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StopHook<'a> {
    /// Empty when the hook has none.
    pub conversation_id: &'a str,
    /// The app goes on because of an earlier Stop hook.
    pub continuation_active: bool,
}

pub fn take_agy_mailbox(hook: &StopHook, env: &Env) -> io::Result<Option<Units>> {
    take_mailbox(hook, agy_mailbox_dir(env).as_deref(), is_uuid)
}

/// Takes the message for a session from `<dir>/<id>.msg`, writes its ID to `<id>.taken`, and gives its text. `is_id` is the format of a session
/// ID; the message ID is always a Bridge input UUID. The rename is the claim: if the host withdrew first, the hook cannot read or continue the
/// message.
pub fn take_mailbox(hook: &StopHook, dir: Option<&str>, is_id: fn(&str) -> bool) -> io::Result<Option<Units>> {
    let Some(dir) = dir.filter(|dir| is_id(hook.conversation_id) && private_agy_mailbox(dir)) else { return Ok(None) };
    let base = path::join(&[dir, &hook.conversation_id.to_lowercase()]);
    let guard = format!("{base}.continued");
    match uninterrupted(|| fs::remove_file(&guard)) {
        Ok(()) => return Ok(None),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if hook.continuation_active {
        return Ok(None);
    }
    let claim = format!("{base}.msg.{}", std::process::id());
    match uninterrupted(|| fs::rename(format!("{base}.msg"), &claim)) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let message = read_message(&claim);
    uninterrupted(|| fs::remove_file(&claim))?;
    let Some((id, text)) = message? else { return Ok(None) };
    create_private(&guard)?;
    let temporary = format!("{base}.msg.{}.tmp", random_uuid());
    let marked = TemporaryFile::create(temporary, 0o600, |file| file.write_all(id.as_bytes()))
        .and_then(|file| file.rename_to(format!("{base}.taken")));
    if let Err(error) = marked {
        let _ = uninterrupted(|| fs::remove_file(&guard));
        return Err(error);
    }
    Ok(Some(text))
}

/// The ID and the text of a claimed message; `None` for one that is not private, too old, or not safe.
fn read_message(claim: &str) -> io::Result<Option<(String, Units)>> {
    let Some(file) = read_agy_mailbox_file(claim) else { return Ok(None) };
    if js::now_ms() as f64 - file.at_ms >= AGY_MAILBOX_TTL_MS {
        return Ok(None);
    }
    let value = js::read_lossless(&file.text).map_err(io::Error::other)?;
    let (Some(Lossless::String(id)), Some(Lossless::String(text))) = (value.get("id"), value.get("text")) else {
        return Ok(None);
    };
    let id = id.to_string_lossy();
    Ok((is_uuid(&id) && safe_agy_text(&screen_text(text))).then(|| (id, text.clone())))
}

/// An empty file that must not exist (flag `wx`).
fn create_private(file: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    close_file(options.open(file)?)
}
