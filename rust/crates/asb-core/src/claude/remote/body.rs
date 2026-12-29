//! The body of a cached reply of claude.ai: a session list, or a stream of server-sent events (`parseClaudeRemoteBody`).

use std::collections::HashSet;
use std::sync::LazyLock;

use base64::Engine as _;
use base64::alphabet::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use flate2::{Decompress, FlushDecompress, Status};
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::Value;
use zstd::stream::raw::{Decoder, Operation};

use super::super::pattern;
use super::super::registry::is_bridge_session;
use crate::js;
use crate::node_url::NodeUrl;
use crate::path::posix;
use crate::text::compact_inline_text;

pub(super) const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_DECODED_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_SESSIONS: usize = 5000;
const GZIP_WINDOW_BITS: u8 = 15;
const OUTPUT_BYTES: usize = 128 * 1024;
const NODE_BLOCK_BYTES: usize = 16 * 1024;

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
    const BASE64: GeneralPurpose = GeneralPurpose::new(
        &STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireNone),
    );
    let Some(found) = CURSOR.captures(cursor) else { return 0.0 };
    // Node.js ignores a last character that is alone.
    let digits = &found[1];
    let digits = if digits.len() % 4 == 1 { &digits[..digits.len() - 1] } else { digits };
    let bytes = BASE64.decode(digits).unwrap_or_default();
    // `toString('ascii')` drops the high bit.
    let decoded: String = bytes.into_iter().map(|byte| char::from(byte & 0x7f)).collect();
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
        let Some(found) = url.and_then(|url| NodeUrl::parse(url, None)).filter(|found| !found.is_file) else {
            continue;
        };
        let url = &found.url;
        let is_empty = |part: Option<&str>| part.is_none_or(str::is_empty);
        let has_credentials = !url.username().is_empty() || !is_empty(url.password());
        if url.scheme() != "https" || has_credentials || !is_empty(url.query()) || !is_empty(url.fragment()) {
            continue;
        }
        let path = found.text(url.path());
        let name = posix::basename(&path);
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

/// `gunzipSync`: joined members, and no more data after a zero byte behind one. An incomplete body gives the text until its end.
fn gunzip(body: &[u8], incomplete: bool) -> Option<Vec<u8>> {
    let mut text = Vec::new();
    let mut rest = body;
    loop {
        let mut member = Decompress::new_gzip(GZIP_WINDOW_BITS);
        loop {
            text.reserve(OUTPUT_BYTES);
            let read_before = member.total_in();
            let status = member.decompress_vec(rest, &mut text, FlushDecompress::None).ok()?;
            rest = &rest[(member.total_in() - read_before) as usize..];
            if text.len() > MAX_DECODED_BYTES {
                return None;
            }
            if status == Status::StreamEnd {
                break;
            }
            if text.len() < text.capacity() {
                // The member needs more input than there is.
                return incomplete.then_some(text);
            }
        }
        if rest.first().is_none_or(|byte| *byte == 0) {
            return Some(text);
        }
    }
}

/// `zstdDecompressSync`: the first frame. Node.js reads the next one too when the last one gave text and the whole text fills its output blocks of
/// 16 KiB; other bytes there are an error.
fn unpack_zstd(body: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = Decoder::new().ok()?;
    let mut block = vec![0; OUTPUT_BYTES];
    let mut text = Vec::new();
    let mut rest = body;
    let mut start_of_frame = 0;
    loop {
        let step = decoder.run_on_buffers(rest, &mut block).ok()?;
        rest = &rest[step.bytes_read..];
        text.extend_from_slice(&block[..step.bytes_written]);
        if text.len() > MAX_DECODED_BYTES {
            return None;
        }
        if step.remaining == 0 {
            if rest.is_empty() || text.len() == start_of_frame || !text.len().is_multiple_of(NODE_BLOCK_BYTES) {
                return Some(text);
            }
            start_of_frame = text.len();
            continue;
        }
        if rest.is_empty() && step.bytes_written < block.len() {
            return None;
        }
    }
}

fn decode_body(body: &[u8], incomplete: bool) -> Option<String> {
    let bytes = match body {
        [0x1f, 0x8b, ..] => gunzip(body, incomplete)?,
        [0x28, 0xb5, 0x2f, 0xfd, ..] => unpack_zstd(body)?,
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
