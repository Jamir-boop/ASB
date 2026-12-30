//! The turns, pages, and cursors of all chat readers (the shared part of `src/claude-chat.mjs`), and the check of a chat of a group member.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::sync::LazyLock;

use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{ChatError, NO_CHAT};
use crate::agy::screen::pattern;
use crate::claude::envelope::is_phone_peer;
use crate::data_cache::{StatSignature, path_signature};
use crate::folder::is_file;
use crate::js::{self, Lossless, NoPrimitive};
use crate::limits::{CHAT_HISTORY_LIMIT, MAX_CHAT_REPLY_BYTES, MESSAGE_TEXT_LIMIT};
use crate::message_text::cut_text;
use crate::path;
use crate::phone_files::{Attachment, apply_phone_attachments};
use crate::platform::Platform;
use crate::runtime_text::{SystemCall as _, read_range, uninterrupted};
use crate::safe_file::owned;

pub const MAX_TURNS: usize = 30;
pub(super) const MAX_NAME: usize = 128;
const MAX_TOOLS: usize = 40;
const MAX_RUN: usize = 12;
pub(super) const MAX_TOOL_NAME: usize = 64;
pub(super) const MAX_TOOL_LABEL: usize = 120;
const MAX_CURSOR_LENGTH: usize = 128;
const TAIL_BYTES: u64 = 8 * 1024 * 1024;
/// The reply without turns: `{"api":1,"threadId":<512 characters>,"turns":[],"more":false,"older":<128 characters>}`. It has room for the longest
/// cursor and the route envelope.
const ENVELOPE_BYTES: usize = 698;

/// What a route asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChatOptions<'a> {
    /// The text turns of the page; a number that is not from 1 to 30 is 30.
    pub limit: usize,
    /// Also a line for each tool call, and the attachments of a phone message.
    pub tools: bool,
    /// The cursor of the page before (`older`).
    pub before: Option<&'a str>,
}

impl Default for ChatOptions<'_> {
    fn default() -> Self {
        Self { limit: MAX_TURNS, tools: false, before: None }
    }
}

impl ChatOptions<'_> {
    pub(super) fn count(&self) -> usize {
        if (1..=MAX_TURNS).contains(&self.limit) { self.limit } else { MAX_TURNS }
    }
}

/// One page of a chat, oldest turn first.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatPage {
    /// The turns and tool items as JSON.
    pub turns: Vec<Value>,
    pub more: bool,
    pub older: Option<String>,
}

impl ChatPage {
    /// `{ turns, more, older }`
    pub fn to_value(&self) -> Value {
        self.add_to(Map::new())
    }

    /// The body of a chat route.
    pub fn reply(&self, thread_id: &str) -> Value {
        self.add_to(Map::from_iter([("api".to_owned(), json!(1)), ("threadId".to_owned(), json!(thread_id))]))
    }

    fn add_to(&self, mut map: Map<String, Value>) -> Value {
        map.insert("turns".into(), Value::Array(self.turns.clone()));
        map.insert("more".into(), self.more.into());
        if let Some(older) = &self.older {
            map.insert("older".into(), older.as_str().into());
        }
        map.into()
    }
}

/// The answer to a request that can have an `If-None-Match`.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatReply {
    /// 304
    NotModified { etag: String },
    /// 200; an older page has no ETag.
    Page { etag: Option<String>, page: ChatPage },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    User,
    Assistant,
    Peer,
}

/// A turn with its whole text.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RawTurn {
    pub role: Role,
    /// The sender of a peer turn.
    pub name: Option<String>,
    pub text: String,
    pub at_ms: f64,
    /// A phone turn of ASB (contract P2): the sender identity of the ASB proxy row, with no text prefix.
    pub from_phone: bool,
}

impl RawTurn {
    pub fn user(text: impl Into<String>, at_ms: f64) -> Self {
        Self { role: Role::User, name: None, text: text.into(), at_ms, from_phone: false }
    }

    pub fn assistant(text: impl Into<String>, at_ms: f64) -> Self {
        Self { role: Role::Assistant, ..Self::user(text, at_ms) }
    }

    pub fn peer(name: String, text: impl Into<String>, at_ms: f64) -> Self {
        let from_phone = is_phone_peer(&name);
        Self { role: Role::Peer, name: Some(name), from_phone, ..Self::user(text, at_ms) }
    }

    /// The turn as the reply has it, and if it has attachment lines. They are read before the text cut.
    pub fn shape(&self, tools: bool, key: String) -> (Turn, bool) {
        let attached = apply_phone_attachments(&self.text, self.role == Role::User, self.from_phone, tools);
        let Some(attached) = attached else { return (self.unattached(key), false) };
        let turn = self.with_text(&attached.text, key);
        (Turn { attachments: attached.attachments, ..turn }, true)
    }

    /// The turn with its own text.
    pub fn unattached(&self, key: String) -> Turn {
        self.with_text(&self.text, key)
    }

    fn with_text(&self, text: &str, key: String) -> Turn {
        Turn {
            role: self.role,
            name: self.name.clone(),
            text: cut_text(text).into_owned(),
            at_ms: self.at_ms,
            from_phone: self.from_phone,
            attachments: None,
            cut: text.chars().nth(MESSAGE_TEXT_LIMIT).is_some(),
            cut_first: false,
            key,
        }
    }
}

/// A text turn of a reply.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Turn {
    pub role: Role,
    pub name: Option<String>,
    pub text: String,
    pub at_ms: f64,
    pub from_phone: bool,
    pub attachments: Option<Vec<Attachment>>,
    pub cut: bool,
    /// The JSON of Pi and mcode has `cut` before `atMs`.
    pub cut_first: bool,
    /// The position of the turn, as the cursor has it.
    pub key: String,
}

/// One line for a tool call.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ToolItem {
    pub name: String,
    pub label: String,
    pub state: &'static str,
    pub at_ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum ChatItem {
    Turn(Turn),
    Tool(ToolItem),
}

impl ChatItem {
    fn is_tool(&self) -> bool {
        matches!(self, Self::Tool(_))
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Tool(ToolItem { name, label, state, at_ms }) => {
                json!({ "role": "tool", "name": name, "label": label, "state": state, "atMs": js::number(*at_ms) })
            }
            Self::Turn(turn) => turn.to_value(),
        }
    }
}

impl Turn {
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        let mut set = |key: &str, value: Value| map.insert(key.to_owned(), value);
        let role = match self.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Peer => "peer",
        };
        set("role", role.into());
        if let Some(name) = &self.name {
            set("name", name.as_str().into());
        }
        set("text", self.text.as_str().into());
        if self.cut_first {
            set("cut", self.cut.into());
        }
        set("atMs", js::number(self.at_ms));
        if self.from_phone {
            set("fromPhone", true.into());
        }
        if let Some(files) = &self.attachments {
            let files = files.iter().map(|file| json!({ "name": file.name, "size": js::number(file.size as f64) }));
            set("attachments", files.collect());
        }
        if !self.cut_first {
            set("cut", self.cut.into());
        }
        map.into()
    }
}

/// `Date.parse(record.timestamp)`, or 0.
pub(super) fn time_of(timestamp: Option<&Value>) -> Result<f64, NoPrimitive> {
    let Some(timestamp) = timestamp else { return Ok(0.0) };
    Ok(js::date_parse(&js::try_string_of(timestamp)?).unwrap_or(0) as f64)
}

/// `[...text].slice(0, count).join('')`
pub(super) fn first_points(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// The first line of a tool name without control characters, at most 64 code points.
pub(super) fn clean_tool_name(value: &str) -> String {
    let line = value.split('\n').next().unwrap_or_default().replace(char::is_control, "");
    first_points(js::trim(&line), MAX_TOOL_NAME)
}

/// `text.replace(/<system-reminder>[\s\S]*?<\/system-reminder>/g, '')`
pub(super) fn without_reminders(text: &str) -> String {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    let mut result = String::new();
    let mut rest = text;
    while let Some((before, reminder)) = rest.split_once(OPEN) {
        let Some((_, after)) = reminder.split_once(CLOSE) else { break };
        result.push_str(before);
        rest = after;
    }
    result + rest
}

/// The name and the session ID of the first line from `peerHeader` in bridge/src/delivery.ts, including the legacy format in older logs.
pub(super) fn peer_header(line: &str) -> Option<(Option<&str>, &str)> {
    static HEADER: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^Peer message(?: \S+)? from (?:([^,\[\]\r\n]+), )?sessionId (\S+)$"));
    static LEGACY_HEADER: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"^\[ASB Bridge peer message(?: \S+)? from (?:([^,\[\]\r\n]+), )?sessionId (\S+?)\. [^\]]+\]$")
    });
    let found = HEADER.captures(line).or_else(|| LEGACY_HEADER.captures(line))?;
    Some((found.get(1).map(|name| name.as_str()), found.get(2)?.as_str()))
}

/// The first line of a message without its `\r`, and the text after it.
pub(super) fn header_line(message: &str) -> (&str, &str) {
    let (line, body) = message.split_once('\n').unwrap_or((message, ""));
    (line.strip_suffix('\r').unwrap_or(line), body)
}

/// A peer message wrapped with peerHeader; `None` when the first line does not match the header shape.
pub(super) fn peer_turn(message: &str, at_ms: f64) -> Option<RawTurn> {
    let (header, body) = header_line(message);
    let (name, session_id) = peer_header(header)?;
    let name = match name {
        Some(name) => js::trim(name).to_owned(),
        None => format!("sessionId {session_id}"),
    };
    (!name.is_empty()).then(|| RawTurn::peer(first_points(&name, MAX_NAME), body, at_ms))
}

/// The lines of a part of a file as text, and where each one starts. A place counts the bytes of the decoded lines.
pub(super) fn text_lines(bytes: &[u8], offset: u64) -> impl Iterator<Item = (u64, std::borrow::Cow<'_, str>)> {
    let mut next = offset;
    bytes.split(|byte| *byte == b'\n').map(move |line| {
        let line = String::from_utf8_lossy(line);
        let start = next;
        next += line.len() as u64 + 1;
        (start, line)
    })
}

/// The JSON text of the values that name one state of one file. A cursor of another scope is not valid.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Scope(String);

impl Scope {
    pub fn new(values: &[Value]) -> Self {
        Self(js::stringify(&values.into()))
    }

    /// `chatFileIdentity`: the file, also when it grows.
    pub fn identity(file: &str, stat: &StatSignature) -> Self {
        Self::new(&[file.into(), js::number(stat.dev), js::number(stat.ino)])
    }

    /// `chatFileSnapshot`: the file with this content.
    pub fn snapshot(file: &str, stat: &StatSignature) -> Self {
        let numbers = [stat.dev, stat.ino, stat.size, stat.mtime_ms, stat.ctime_ms].map(js::number);
        Self::new(&[&[file.into()], &numbers[..]].concat())
    }

    fn tag(&self, position: &str) -> String {
        static CURSOR_KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
            let mut key = [0; 32];
            getrandom::fill(&mut key).expect("the system has a random source");
            key
        });
        let text = format!("[{},{}]", self.0, js::stringify(&position.into()));
        let mac = Hmac::<Sha256>::new_from_slice(&*CURSOR_KEY).expect("each key length is good").chain_update(text);
        BASE64_URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    /// The ETag of a reply: the file identity, its size and change time, and the query. No path, no session ID, and no text go into it, so it is
    /// safe to send to a phone.
    pub fn etag(&self, limit: usize, tools: bool) -> String {
        format!("W/\"{}-{limit}-{}\"", &self.tag("")[..22], u8::from(tools))
    }

    fn cursor(&self, key: &str, through: &str) -> String {
        let position = format!("{key}.{through}");
        format!("{position}.{}", self.tag(&position))
    }
}

/// The first 22 characters of the SHA-256 of a position.
pub(super) fn position_tag(position: &Value) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(js::stringify(position)))[..22].to_owned()
}

/// `validChatCursor`: printable ASCII, at most 128 characters.
pub fn valid_chat_cursor(value: &str) -> bool {
    (1..=MAX_CURSOR_LENGTH).contains(&value.len()) && value.bytes().all(|byte| (b' '..=b'~').contains(&byte))
}

/// A checked cursor: the page has the turns before the one with `key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Cursor {
    pub key: String,
    /// Where the first page ended.
    pub through: String,
}

impl Cursor {
    /// `chatBefore`
    pub fn read(before: Option<&str>, scope: &Scope) -> Result<Option<Self>, ChatError> {
        let Some(before) = before else { return Ok(None) };
        let is_word = |text: &str, min: usize, max: usize| {
            (min..=max).contains(&text.len())
                && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        };
        if let [key, through, tag] = before.split('.').collect::<Vec<_>>()[..]
            && valid_chat_cursor(before)
            && is_word(key, 1, 39)
            && is_word(through, 0, 36)
            && is_word(tag, 43, 43)
            && is_equal_in_constant_time(tag, &scope.tag(&format!("{key}.{through}")))
        {
            return Ok(Some(Self { key: key.to_owned(), through: through.to_owned() }));
        }
        Err(ChatError::InvalidCursor)
    }
}

/// `timingSafeEqual` of two texts with one length.
fn is_equal_in_constant_time(left: &str, right: &str) -> bool {
    let difference = left.bytes().zip(right.bytes()).fold(0, |sum, (left, right)| sum | (left ^ right));
    std::hint::black_box(difference) == 0
}

/// `Number.isSafeInteger(value)`
pub(super) fn is_safe_integer(value: f64) -> bool {
    value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

/// Reads older pages against the original end of this append-only file, not the current moving tail.
fn file_end(cursor: Option<&Cursor>, stat: &StatSignature) -> Result<u64, ChatError> {
    let Some(cursor) = cursor else { return Ok(stat.size as u64) };
    let end = js::parse_number(&cursor.through);
    let offset = js::parse_number(cursor.key.split('_').next().unwrap_or_default());
    let is_good = is_safe_integer(end) && end <= stat.size && is_safe_integer(offset) && (0.0..end).contains(&offset);
    if is_good { Ok(end as u64) } else { Err(ChatError::InvalidCursor) }
}

/// The page that a request asks for.
pub(super) struct PageQuery<'a> {
    pub count: usize,
    pub position: Option<&'a Cursor>,
    /// `None` when the page can have no cursor.
    pub scope: Option<&'a Scope>,
    pub through: &'a str,
}

impl PageQuery<'_> {
    /// The page of these items (`chatPage`). `None`: the backwards scan still needs an anchor, more turns, or one turn of lookahead. `is_final` is the
    /// last read of the scan.
    pub fn page(
        &self,
        mut items: Vec<ChatItem>,
        truncated: bool,
        is_final: bool,
    ) -> Result<Option<ChatPage>, ChatError> {
        let texts: Vec<usize> = (0..items.len()).filter(|index| !items[*index].is_tool()).collect();
        let floor = texts.len().saturating_sub(CHAT_HISTORY_LIMIT);
        let has_key = |index: usize, key: &str| matches!(&items[texts[index]], ChatItem::Turn(turn) if turn.key == key);
        let end = match self.position {
            None => Some(texts.len()),
            Some(position) => (floor + 1..texts.len()).find(|index| has_key(*index, &position.key)),
        };
        let start = floor.max(end.unwrap_or(0).saturating_sub(self.count));
        if !is_final && if end.is_none() { texts.len() <= CHAT_HISTORY_LIMIT } else { start == 0 } {
            return Ok(None);
        }
        let end = end.ok_or(ChatError::InvalidCursor)?;
        // Keep tools between the last text in this page and the next page's first text.
        if let Some(index) = texts.get(end) {
            items.truncate(*index);
        }
        if start > 0 || (self.position.is_some() && truncated) {
            items.drain(..texts[start]);
        }
        let keys = items.iter().filter_map(|item| match item {
            ChatItem::Turn(turn) => Some(turn.key.clone()),
            ChatItem::Tool(_) => None,
        });
        let keys: Vec<String> = keys.collect();
        let (turns, more, dropped) = fit(items, truncated || start > 0);
        // A cursor only when a turn stands before the first one of the page.
        let older = self
            .scope
            .filter(|_| start + dropped > floor)
            .and_then(|scope| Some(scope.cursor(keys.get(dropped)?, self.through)));
        Ok(Some(ChatPage { turns, more, older }))
    }
}

/// An item of a reply with the size of its JSON text.
struct Measured {
    value: Value,
    is_tool: bool,
    bytes: usize,
}

impl Measured {
    fn new(item: ChatItem) -> Self {
        let value = item.to_value();
        Self { bytes: js::stringify(&value).len(), is_tool: item.is_tool(), value }
    }
}

/// The items in runs of tool items; each turn is alone.
fn runs(items: &[Measured]) -> impl Iterator<Item = &[Measured]> {
    items.chunk_by(|left, right| left.is_tool && right.is_tool)
}

/// The one item for the rest of a long run.
fn more_tools(run: &[Measured]) -> Option<Value> {
    run.len().checked_sub(MAX_RUN).filter(|rest| *rest > 0).map(|rest| json!({ "role": "tool", "more": rest }))
}

/// The bytes of the reply with these items after `collapse_runs`.
fn reply_bytes(items: &[Measured], more: bool) -> usize {
    let (mut count, mut bytes) = (0, ENVELOPE_BYTES - usize::from(more));
    for run in runs(items) {
        let shown = &run[..run.len().min(MAX_RUN)];
        count += shown.len();
        bytes += shown.iter().map(|item| item.bytes).sum::<usize>();
        if let Some(rest) = more_tools(run) {
            count += 1;
            bytes += js::stringify(&rest).len();
        }
    }
    bytes + count.saturating_sub(1)
}

/// Contract T: a run of more than 12 tool items ends in one `more` item with the count of the rest of that run.
fn collapse_runs(items: &[Measured]) -> Vec<Value> {
    runs(items).flat_map(|run| run.iter().take(MAX_RUN).map(|item| item.value.clone()).chain(more_tools(run))).collect()
}

/// The turns that fit a reply, its `more`, and the count of the text turns that did not fit (`fitClaudeTools`; without tool items it is
/// `fitChatTurns`). At most 40 tool items stay, the newest ones.
fn fit(mut items: Vec<ChatItem>, more: bool) -> (Vec<Value>, bool, usize) {
    let mut extra = items.iter().filter(|item| item.is_tool()).count().saturating_sub(MAX_TOOLS);
    items.retain(|item| {
        let is_extra = extra > 0 && item.is_tool();
        extra -= usize::from(is_extra);
        !is_extra
    });
    let mut kept: Vec<Measured> = items.into_iter().map(Measured::new).collect();
    // The size cut drops tool items first and then the oldest text turns; the measure is of the collapsed form, so the reply that is sent never
    // exceeds the cap after a run collapses to its `more` item.
    let (mut more, mut dropped) = (more, 0);
    while !kept.is_empty() && reply_bytes(&kept, more) > MAX_CHAT_REPLY_BYTES {
        if let Some(tool) = kept.iter().position(|item| item.is_tool) {
            kept.remove(tool);
        } else {
            kept.remove(0);
            (more, dropped) = (true, dropped + 1);
        }
    }
    (collapse_runs(&kept), more, dropped)
}

/// The items of a part of a file, and if older turns of this part are not in them.
type Parsed = (Vec<ChatItem>, bool);

/// The page of an append-only transcript. `parse` gets the lines of the end of the file and where they start.
pub(super) fn read_file_page(
    file: &str,
    stat: &StatSignature,
    options: &ChatOptions,
    parse: impl Fn(&[u8], u64) -> Result<Parsed, ChatError>,
) -> Result<ChatPage, ChatError> {
    let scope = Scope::identity(file, stat);
    let position = Cursor::read(options.before, &scope)?;
    let end = file_end(position.as_ref(), stat)?;
    let query = PageQuery {
        count: options.count(),
        position: position.as_ref(),
        scope: Some(&scope),
        through: &js::number_text(end as f64),
    };
    let check_file = || -> Result<(), ChatError> {
        let current = path_signature(file)?;
        let is_same = current.size >= end as f64 && Scope::identity(file, &current) == scope;
        if is_same { Ok(()) } else { Err(ChatError::InvalidCursor) }
    };
    let handle = open_file(file)?;
    if position.is_some() {
        check_file()?;
    }
    // Keep the usual 8 MiB fast path; only a sparse tail needs more bytes to prove there is another page.
    // shortcut: leave very sparse history beyond 32 MiB unread, use a streaming backwards parser if it needs a larger window.
    let cap = end.min(4 * TAIL_BYTES);
    let mut length = end.min(TAIL_BYTES);
    let mut bytes = Vec::new();
    loop {
        let start = end - length;
        let missing = length - bytes.len() as u64;
        let mut window = read_range(&handle, start, missing).with_call("read")?;
        if (window.len() as u64) < missing {
            return Err(match position {
                Some(_) => ChatError::InvalidCursor,
                None => ChatError::new("Cannot read the chat tail."),
            });
        }
        window.append(&mut bytes);
        bytes = window;
        // The first line of the window can be a part of a line.
        let skipped = match bytes.iter().position(|byte| *byte == b'\n') {
            _ if start == 0 => 0,
            Some(newline) => newline + 1,
            None => bytes.len(),
        };
        let (items, dropped) = parse(&bytes[skipped..], start + skipped as u64)?;
        if let Some(mut page) = query.page(items, start > 0 || dropped, length == cap)? {
            if position.is_some() {
                check_file()?;
            } else if stat.size > TAIL_BYTES as f64 {
                page.more = true;
            }
            return Ok(page);
        }
        length = cap.min(length * 2);
    }
}

/// Opens a file for a read. No wait for a writer when the path is a pipe.
pub(super) fn open_file(file: &str) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, rustix::fs::OFlags::NONBLOCK.bits().cast_signed());
    let mut opened = options.open(file);
    // Another program has a write lease on the file (a file server): the system asks for it, and an open without the flag waits until it is back.
    if opened.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock) && is_file(file) {
        opened = File::open(file);
    }
    opened.with_path("open", file)
}

/// `lstat` of a transcript of an app: a regular file of this user, and no link. No byte of another file is read.
pub(super) fn own_file(file: &str, platform: Platform) -> Result<StatSignature, ChatError> {
    let info = uninterrupted(|| fs::symlink_metadata(file)).with_path("lstat", file)?;
    if !info.is_file() || !owned(&info, platform) {
        return Err(ChatError::new(NO_CHAT));
    }
    Ok(path_signature(file)?)
}

/// The path rule of the Pi and mcode transcripts.
pub(super) fn own_jsonl_file(file: &str) -> Result<StatSignature, ChatError> {
    if !path::is_absolute(file) || !file.ends_with(".jsonl") {
        return Err(ChatError::new(NO_CHAT));
    }
    own_file(file, Platform::CURRENT)
}

/// A chat reply of another machine that the home can pass on: a list of turns below the size limit. Its other parts can come from another ASB version,
/// and each reader passes over what it does not know.
pub fn valid_chat_reply(value: &Lossless) -> bool {
    matches!(value.get("turns"), Some(Lossless::Array(_)))
        && js::stringify_lossless(value).len() <= MAX_CHAT_REPLY_BYTES
}
