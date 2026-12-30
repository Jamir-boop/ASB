//! The body of a cached reply of claude.ai: a session list, or a stream of server-sent events (`parseClaudeRemoteBody`).

use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::sync::LazyLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use flate2::read::MultiGzDecoder;
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::Value;
use url::Url;

use super::super::pattern;
use super::super::registry::is_bridge_session;
use crate::js;
use crate::path::posix;
use crate::text::compact_inline_text;

pub(super) const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_DECODED_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_SESSIONS: usize = 5000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BodyKind {
    List,
    #[default]
    Watch,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BodyOptions<'a> {
    pub kind: BodyKind,
    /// The cursor from which the watch goes on.
    pub start_cursor: &'a str,
    /// The app still writes the body.
    pub incomplete: bool,
    pub mtime_ms: f64,
}

/// A session of claude.ai as one reply has it.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteSession {
    pub title: String,
    pub project_name: String,
    pub worker_status: String,
    pub session_status: String,
    pub connection_status: String,
    pub environment_kind: String,
    pub unread: Option<bool>,
    pub created_at_ms: f64,
    pub updated_at_ms: f64,
    pub event_at_ms: f64,
    pub status_bucket: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteResponse {
    pub kind: BodyKind,
    pub start_cursor: String,
    pub last_cursor: String,
    /// When the server sent the last part, or 0 when a cursor is not valid.
    pub observed_at_ms: f64,
    pub mtime_ms: f64,
    /// By session ID; `None` is a removed session.
    pub records: IndexMap<String, Option<RemoteSession>>,
}

/// The link that opens a session of claude.ai in the Claude app, or an empty text.
pub fn claude_remote_deep_link(id: &str) -> String {
    if is_bridge_session(id) { format!("claude://code/{id}") } else { String::new() }
}

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn timestamp(value: &Value, key: &str) -> f64 {
    let at_ms = value.get(key).and_then(Value::as_str).and_then(js::date_parse);
    at_ms.filter(|at_ms| *at_ms > 0).unwrap_or(0) as f64
}

/// The time in a cursor, or 0 when it is not valid.
fn cursor_time(cursor: &str) -> f64 {
    static CURSOR: LazyLock<Regex> = LazyLock::new(|| pattern("^([A-Za-z0-9+/]{4,80})={0,2}$"));
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| pattern("^[0-9]{18,20}$"));
    let Some(found) = CURSOR.captures(cursor) else { return 0.0 };
    let decoded = STANDARD_NO_PAD.decode(&found[1]).unwrap_or_default();
    let decoded = String::from_utf8(decoded).unwrap_or_default();
    if !DIGITS.is_match(&decoded) {
        return 0.0;
    }
    decoded.parse::<u128>().map_or(0.0, |nanoseconds| (nanoseconds / 1_000_000) as f64)
}

fn project_name(config: Option<&Value>) -> String {
    let sources = config.and_then(|config| config.get("sources")).and_then(Value::as_array);
    let mut names = IndexSet::new();
    for source in sources.into_iter().flatten().take(20) {
        // Repository metadata can be absent or incomplete.
        let url = source.get("url").and_then(Value::as_str).filter(|_| text_of(source, "type") == "git");
        let Some(url) = url.and_then(|url| Url::parse(url).ok()) else { continue };
        let is_empty = |part: Option<&str>| part.is_none_or(str::is_empty);
        let has_credentials = !url.username().is_empty() || !is_empty(url.password());
        if url.scheme() != "https" || has_credentials || !is_empty(url.query()) || !is_empty(url.fragment()) {
            continue;
        }
        let name = posix::basename(url.path());
        let name = name.strip_suffix(".git").unwrap_or(name);
        if !name.is_empty() && name.len() <= 128 {
            names.insert(name.to_owned());
        }
    }
    let names: Vec<String> = names.into_iter().collect();
    names.join(", ").chars().take(140).collect()
}

fn enum_value(value: &Value, key: &str, prefix: &str) -> String {
    let text = text_of(value, key);
    text.strip_prefix(prefix).unwrap_or(text).to_lowercase()
}

fn session_id(value: &Value) -> Option<&str> {
    value.get("id").and_then(Value::as_str).filter(|id| is_bridge_session(id))
}

fn session_record(value: &Value) -> Option<(String, RemoteSession)> {
    let id = session_id(value)?.to_owned();
    let created_at_ms = timestamp(value, "created_at");
    let event_at_ms = timestamp(value, "last_event_at");
    // Read state, connection, and title changes can move updated_at without a turn.
    let times = [event_at_ms, timestamp(value, "updated_at"), created_at_ms];
    let session = RemoteSession {
        title: compact_inline_text(text_of(value, "title")).chars().take(140).collect(),
        project_name: project_name(value.get("config")),
        worker_status: enum_value(value, "worker_status", "WORKER_STATUS_"),
        session_status: enum_value(value, "status", "SESSION_STATUS_"),
        connection_status: enum_value(value, "connection_status", "CONNECTION_STATUS_"),
        environment_kind: text_of(value, "environment_kind").to_owned(),
        unread: value.get("unread").and_then(Value::as_bool),
        created_at_ms,
        updated_at_ms: times.into_iter().find(|at_ms| *at_ms != 0.0).unwrap_or(0.0),
        event_at_ms,
        status_bucket: text_of(value, "status_bucket").to_owned(),
    };
    Some((id, session))
}

/// The last `MAX_SESSIONS` sessions in the order of their last change.
#[derive(Default)]
struct Records(Vec<(String, Option<RemoteSession>)>);

impl Records {
    fn remember(&mut self, value: &Value, is_removed: bool) {
        let record = if is_removed {
            session_id(value).map(|id| (id.to_owned(), None))
        } else {
            session_record(value).map(|(id, session)| (id, Some(session)))
        };
        self.0.extend(record);
        // A removal from the front of a map for each frame would take too long for a body with very many frames.
        if self.0.len() >= 4 * MAX_SESSIONS {
            self.cut();
        }
    }

    fn cut(&mut self) {
        let mut ids = HashSet::new();
        let is_last: Vec<bool> =
            self.0.iter().rev().map(|(id, _)| ids.len() < MAX_SESSIONS && ids.insert(id.clone())).collect();
        let mut is_last = is_last.into_iter().rev();
        self.0.retain(|_| is_last.next() == Some(true));
    }

    fn finish(mut self) -> IndexMap<String, Option<RemoteSession>> {
        self.cut();
        self.0.into_iter().collect()
    }
}

/// The text of a packed body; `None` when it is damaged or too long. An incomplete body gives the text until its end.
fn unpack(body: impl Read, incomplete: bool) -> Option<Vec<u8>> {
    let mut text = Vec::new();
    match body.take(MAX_DECODED_BYTES as u64 + 1).read_to_end(&mut text) {
        Err(error) if !incomplete || error.kind() != ErrorKind::UnexpectedEof => None,
        _ => (text.len() <= MAX_DECODED_BYTES).then_some(text),
    }
}

fn decode_body(body: &[u8], incomplete: bool) -> Option<String> {
    let bytes = match body {
        [0x1f, 0x8b, ..] => unpack(MultiGzDecoder::new(body), incomplete)?,
        [0x28, 0xb5, 0x2f, 0xfd, ..] => unpack(zstd::Decoder::new(body).ok()?, false)?,
        _ if incomplete => return None,
        _ => body.to_vec(),
    };
    Some(String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
}

/// The value of an `event:`, `id:`, or `data:` line. `None` for another line, and for a value with a line break that ends no line.
fn field_of<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let value = line.strip_prefix(name)?.strip_prefix(':')?;
    let value = value.strip_prefix(' ').unwrap_or(value);
    (!value.contains(['\r', '\u{2028}', '\u{2029}'])).then_some(value)
}

/// `None` for a body with no valid content.
pub fn parse_claude_remote_body(body: &[u8], options: &BodyOptions) -> Option<RemoteResponse> {
    static FRAME_END: LazyLock<Regex> = LazyLock::new(|| pattern(r"\r?\n\r?\n"));
    if body.len() > MAX_BODY_BYTES {
        return None;
    }
    let text = decode_body(body, options.incomplete).filter(|text| !text.is_empty())?;
    let mut records = Records::default();
    let mut last_cursor = String::new();
    let mut observed_at_ms = 0.0;
    let mut has_invalid_receipt = false;
    if options.kind == BodyKind::List {
        let value = js::parse(&text).ok()?;
        for row in value.get("data")?.as_array()?.iter().take(MAX_SESSIONS) {
            records.remember(row, false);
        }
        last_cursor = text_of(&value, "resume_token").to_owned();
        observed_at_ms = cursor_time(&last_cursor);
        has_invalid_receipt = !last_cursor.is_empty() && observed_at_ms == 0.0;
    } else {
        // Only complete SSE frames are observations; a half-written frame is retried on the next read.
        let mut start = 0;
        for end in FRAME_END.find_iter(&text) {
            let frame = &text[start..end.start()];
            start = end.end();
            let (mut event, mut id, mut data) = ("", "", Vec::new());
            for line in frame.split_inclusive('\n') {
                // A `\r` at the end of the frame has no `\n`, so it stays, and the line gives no field.
                let line = line.strip_suffix('\n').map_or(line, |line| line.strip_suffix('\r').unwrap_or(line));
                event = field_of(line, "event").unwrap_or(event);
                id = field_of(line, "id").unwrap_or(id);
                data.extend(field_of(line, "data"));
            }
            if !id.is_empty() || event == "sync" {
                let receipt = cursor_time(id);
                if receipt == 0.0 {
                    has_invalid_receipt = true;
                } else {
                    id.clone_into(&mut last_cursor);
                    observed_at_ms = receipt.max(observed_at_ms);
                }
            }
            let is_removed = match event {
                "added" | "changed" => false,
                "removed" | "deleted" => true,
                _ => continue,
            };
            // An incomplete source frame gives no record.
            if let Ok(value) = js::parse(&data.join("\n")) {
                records.remember(&value, is_removed);
            }
        }
    }
    let records = records.finish();
    if records.is_empty() && last_cursor.is_empty() {
        return None;
    }
    Some(RemoteResponse {
        kind: options.kind,
        start_cursor: options.start_cursor.to_owned(),
        last_cursor,
        observed_at_ms: match (has_invalid_receipt, observed_at_ms) {
            (true, _) => 0.0,
            (false, 0.0) => options.mtime_ms,
            (false, at_ms) => at_ms,
        },
        mtime_ms: options.mtime_ms,
        records,
    })
}
