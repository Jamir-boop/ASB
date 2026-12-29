//! The chat of one OpenCode session (`src/opencode-chat.mjs`): the newest user prompts, assistant text, and Bridge peer messages of the row's own
//! database. Any missing table or column, lock, or other error is an error of the read, so the route answers 404 and never retries.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Value, json};

use super::ChatError;
use super::page::{
    ChatItem, ChatOptions, ChatPage, Cursor, MAX_NAME, PageQuery, RawTurn, Scope, first_points, is_safe_integer,
    position_tag, without_reminders,
};
use crate::agy::screen::pattern;
use crate::claude::registry::is_phone_name;
use crate::data_cache::path_signature;
use crate::js;
use crate::sqlite::{Row, open_read_only, read_rows};

/// The busy timeout of a read-only open: a database that a write holds gives an error after this time, not a wait loop.
const BUSY: Duration = Duration::from_millis(250);
/// The bounded read: newest-first pages of this many messages, and at most this many message rows in total (then `more`).
const PAGE_SIZE: usize = 200;
const MAX_MESSAGES: usize = 2_000;
const MESSAGE_COLUMNS: [&str; 4] = ["session_id", "type", "time_created", "data"];
const PART_COLUMNS: [&str; 5] = ["session_id", "message_id", "type", "time_created", "data"];
/// The stores of Rune and the official app (`rune-opencode`, `rune-opencode.stable`, `.beta`, backups) hold internal sessions; ASB never opens
/// them.
static RUNE_DIR: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)(?:^|[\\/])rune-opencode[^\\/]*(?:[\\/]|$)"));

/// The limits of one read.
#[derive(Clone, Copy, Debug)]
pub struct ReadLimits<'a> {
    pub page_size: usize,
    pub max_messages: usize,
    /// Gets the count of the message rows that the read looked at.
    pub messages_read: Option<&'a Cell<usize>>,
}

impl Default for ReadLimits<'_> {
    fn default() -> Self {
        Self { page_size: PAGE_SIZE, max_messages: MAX_MESSAGES, messages_read: None }
    }
}

/// One page of the session, with up to `options.limit` text turns (`readOpenCodeChat`).
pub fn read_open_code_chat(db_path: &str, session_id: &str, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    read_with_limits(db_path, session_id, options, &ReadLimits::default())
}

pub fn read_with_limits(
    db_path: &str,
    session_id: &str,
    options: &ChatOptions,
    limits: &ReadLimits,
) -> Result<ChatPage, ChatError> {
    if db_path.is_empty() || RUNE_DIR.is_match(db_path) {
        return Err(ChatError::new("No OpenCode chat database."));
    }
    if session_id.is_empty() {
        return Err(ChatError::new("No OpenCode session."));
    }
    let scope = database_identity(db_path, session_id)?;
    let position = Cursor::read(options.before, &scope)?;
    let database = open_read_only(db_path, BUSY)?;
    let tables = database.query(
        "select name from sqlite_master where type = 'table' and name in ('session_message', 'session_part');",
    )?;
    let has_table = |name: &str| tables.iter().any(|row| row["name"] == name);
    if !has_table("session_message") {
        return Err(ChatError::new("No OpenCode message table."));
    }
    let has_columns = |table: &str, wanted: &[&str]| -> Result<bool, ChatError> {
        let columns = database.query(&format!("pragma table_info({table});"))?;
        Ok(wanted.iter().all(|name| columns.iter().any(|row| row["name"] == *name)))
    };
    if !has_columns("session_message", &MESSAGE_COLUMNS)? {
        return Err(ChatError::new("OpenCode schema mismatch."));
    }
    let reader = Reader {
        database: &database,
        session_id,
        has_parts: has_table("session_part") && has_columns("session_part", &PART_COLUMNS)?,
        scope: &scope,
        position: position.as_ref(),
        count: options.count(),
        tools: options.tools,
    };
    let page = reader.read(limits)?;
    drop(database);
    if position.is_some() && database_identity(db_path, session_id)? != scope {
        return Err(ChatError::InvalidCursor);
    }
    Ok(page)
}

fn database_identity(db_path: &str, session_id: &str) -> Result<Scope, ChatError> {
    let stat = path_signature(db_path)?;
    Ok(Scope::new(&[session_id.into(), db_path.into(), js::number(stat.dev), js::number(stat.ino)]))
}

fn time_of(value: &Value) -> f64 {
    let at_ms = js::number_of(value);
    if at_ms.is_finite() && at_ms >= 0.0 { at_ms } else { 0.0 }
}

/// `JSON.parse(value)`, or null.
fn json_of(value: &Value) -> Value {
    js::parse(&js::string_of(value)).unwrap_or_default()
}

/// The text parts of a message `data.content`: the shape that OpenCode 2 writes for every message.
fn content_texts(data: &Value) -> Vec<&str> {
    let parts = data["content"].as_array().into_iter().flatten().filter(|part| part["type"] == "text");
    parts.filter_map(|part| part["text"].as_str()).collect()
}

/// The parts of one message: the texts, and each Bridge `send_message` with its session ID.
#[derive(Default)]
struct Parts {
    count: usize,
    /// The shape of a database whose parts moved to their own table. No empty text.
    texts: Vec<String>,
    sends: Vec<(String, String)>,
}

impl Parts {
    fn add(&mut self, data: &Value) {
        self.count += 1;
        let part = json_of(data);
        if part["type"] != "tool" {
            self.texts.extend(part["text"].as_str().filter(|text| !text.is_empty()).map(str::to_owned));
        } else if part["name"] == "send_message" || part["name"] == "asb_bridge_send_message" {
            let input = &part["state"]["input"];
            if let (Some(session_id), Some(text)) = (input["sessionId"].as_str(), input["text"].as_str()) {
                self.sends.push((session_id.to_owned(), text.to_owned()));
            }
        }
    }
}

/// A message with a turn, or an assistant message whose parts can have a reply to a phone.
struct Message {
    turn: Option<RawTurn>,
    sends: Vec<(String, String)>,
    at_ms: f64,
    key: Value,
}

struct Reader<'a> {
    database: &'a Connection,
    session_id: &'a str,
    has_parts: bool,
    scope: &'a Scope,
    position: Option<&'a Cursor>,
    count: usize,
    tools: bool,
}

impl Reader<'_> {
    /// The turns of one session, oldest first, and whether older turns may exist. Reads newest first in pages, so a long session never loads whole: at most
    /// `max_messages` message rows and the parts of those pages only.
    fn read(&self, limits: &ReadLimits) -> Result<ChatPage, ChatError> {
        // The phone rows that wrote to this session (their peer headers); the query reads newest first, so `page` looks for the replies when all
        // messages are there.
        let mut phone_sessions = HashSet::new();
        let mut messages = Vec::new();
        // The tie of two messages with one time_created: `seq` when the table has it, else rowid.
        let columns = read_rows(self.database, "pragma table_info('session_message');", [])?;
        let key = if columns.iter().any(|row| row["name"] == "seq") { "seq" } else { "rowid" };
        let base = format!(
            "select id, type, time_created, data, {key} as sort_key from session_message
    where session_id = ? and type in ('user', 'assistant', 'synthetic')"
        );
        let next = format!(
            "{base} and (time_created < ? or (time_created = ? and {key} < ?))
    order by time_created desc, {key} desc limit ?;"
        );
        // Keep the same newest row for the paging chain, even if more rows are added while the phone polls.
        let through = self.position.map(|position| through_of(&position.through)).transpose()?;
        let ceiling = match through {
            Some(_) => format!(" and (time_created < ? or (time_created = ? and {key} <= ?))"),
            None => String::new(),
        };
        let first = format!("{base}{ceiling} order by time_created desc, {key} desc limit ?;");
        let mut range = self.position.map(|position| position.through.clone()).unwrap_or_default();
        let mut place = through.map(|[time, key]| [time.into(), time.into(), key.into()]);
        let mut sql = &first;
        let (mut read, mut visible, mut exhausted) = (0, 0, false);
        while read < limits.max_messages {
            let take = limits.page_size.min(limits.max_messages - read);
            let values = [vec![SqlValue::from(self.session_id.to_owned())], place.map(Vec::from).unwrap_or_default()];
            let values = values.into_iter().flatten().chain([SqlValue::from(take as f64)]);
            let rows = read_rows(self.database, sql, params_from_iter(values))?;
            let (Some(newest), Some(oldest)) = (rows.first(), rows.last()) else {
                exhausted = true;
                break;
            };
            if read == 0 && range.is_empty() {
                range = range_of(newest).unwrap_or_default();
            }
            read += rows.len();
            let (parts, no_parts) = (self.parts_of(&rows)?, Parts::default());
            for row in &rows {
                let parts = part_key(&row["id"]).and_then(|id| parts.get(&id)).unwrap_or(&no_parts);
                let turn = turn_of(row, parts, &mut phone_sessions);
                visible += usize::from(turn.is_some());
                let is_assistant = row["type"] == "assistant";
                if turn.is_some() || (is_assistant && parts.count > 0) {
                    messages.push(Message {
                        turn,
                        sends: if is_assistant { parts.sends.clone() } else { Vec::new() },
                        at_ms: time_of(&row["time_created"]),
                        key: Value::Array(vec![
                            row["time_created"].clone(),
                            row["id"].clone(),
                            row["sort_key"].clone(),
                        ]),
                    });
                }
            }
            let time = sql_value(&oldest["time_created"]);
            place = Some([time.clone(), time, sql_value(&oldest["sort_key"])]);
            sql = &next;
            if rows.len() < take {
                exhausted = true;
                break;
            }
            if visible > self.count {
                let is_final = self.position.is_none();
                if let Some(page) = self.page(&messages, &phone_sessions, &range, !exhausted, is_final)? {
                    limits.messages_read.inspect(|count| count.set(read));
                    return Ok(page);
                }
            }
        }
        limits.messages_read.inspect(|count| count.set(read));
        self.page(&messages, &phone_sessions, &range, !exhausted, true)?.ok_or(ChatError::InvalidCursor)
    }

    /// The parts of these messages, by message ID.
    fn parts_of(&self, rows: &[Row]) -> Result<HashMap<String, Parts>, ChatError> {
        let mut parts: HashMap<String, Parts> = HashMap::new();
        if !self.has_parts {
            return Ok(parts);
        }
        // Only `id` has no check of its name before. `node:sqlite` binds no `undefined`.
        if rows.iter().any(|row| !row.contains_key("id")) {
            return Err(ChatError::new("Provided value cannot be bound to SQLite parameter 2."));
        }
        let marks = vec!["?"; rows.len()].join(", ");
        let sql = format!(
            "select message_id, type, time_created, data from session_part
    where session_id = ? and type in ('text', 'tool') and message_id in ({marks}) order by time_created;"
        );
        let ids = rows.iter().map(|row| sql_value(&row["id"]));
        let values = [SqlValue::from(self.session_id.to_owned())].into_iter().chain(ids);
        for part in read_rows(self.database, &sql, params_from_iter(values))? {
            if let Some(id) = part_key(&part["message_id"]) {
                parts.entry(id).or_default().add(&part["data"]);
            }
        }
        Ok(parts)
    }

    fn page(
        &self,
        messages: &[Message],
        phone_sessions: &HashSet<String>,
        range: &str,
        truncated: bool,
        is_final: bool,
    ) -> Result<Option<ChatPage>, ChatError> {
        let mut items = Vec::new();
        for message in messages.iter().rev() {
            // The text of each Bridge send_message to a phone row in one assistant message (a tool part with the phone row's session ID): an assistant turn of
            // its own, as the Claude reader shows it.
            let replies = message.sends.iter().filter(|(session_id, _)| phone_sessions.contains(session_id));
            let replies = replies.map(|(_, text)| RawTurn::assistant(text.as_str(), message.at_ms));
            for (index, turn) in message.turn.iter().cloned().chain(replies).enumerate() {
                let key = position_tag(&Value::Array(vec![message.key.clone(), index.into()]));
                items.push(ChatItem::Turn(turn.shape(self.tools, key).0));
            }
        }
        let query = PageQuery {
            count: self.count,
            position: self.position,
            scope: (!range.is_empty()).then_some(self.scope),
            through: range,
        };
        query.page(items, truncated, is_final)
    }
}

/// The time and the key of the newest row of a paging chain.
fn through_of(through: &str) -> Result<[f64; 2], ChatError> {
    match through.split('_').map(js::parse_number).collect::<Vec<_>>()[..] {
        [time, key] if is_safe_integer(time) && is_safe_integer(key) => Ok([time, key]),
        _ => Err(ChatError::InvalidCursor),
    }
}

fn range_of(newest: &Row) -> Option<String> {
    let number = |name: &str| newest[name].as_f64().filter(|value| is_safe_integer(*value)).map(js::number_text);
    Some(format!("{}_{}", number("time_created")?, number("sort_key")?))
}

/// A value of a row as the parameter of a statement.
fn sql_value(value: &Value) -> SqlValue {
    match value {
        Value::Null | Value::Bool(_) => SqlValue::Null,
        Value::String(text) => text.clone().into(),
        Value::Array(bytes) => {
            bytes.iter().filter_map(|byte| byte.as_u64()?.try_into().ok()).collect::<Vec<u8>>().into()
        }
        // An infinity too.
        Value::Number(_) | Value::Object(_) => js::number_of(value).into(),
    }
}

/// The key of a message in a `Map`. A BLOB is an object of its own there, so it finds no part. Only a text has quotes: 5 and "5" are two keys, and so are
/// an infinity and null.
fn part_key(id: &Value) -> Option<String> {
    match id {
        Value::Array(_) => None,
        Value::String(_) => Some(js::stringify(id)),
        _ => Some(js::string_of(id).into_owned()),
    }
}

/// The one turn of one message, or `None`: the real OpenCode shape, where only an assistant message has parts. Only parts of type `text` make text. A
/// user prompt loses its reminder blocks; a peer turn needs the fixed Bridge header.
fn turn_of(row: &Row, parts: &Parts, phone_sessions: &mut HashSet<String>) -> Option<RawTurn> {
    let at_ms = time_of(&row["time_created"]);
    let data = json_of(&row["data"]);
    let joined = |separator: &str| match parts.texts.is_empty() {
        true => content_texts(&data).join(separator),
        false => parts.texts.join(separator),
    };
    if row["type"] == "user" {
        let text = match data["text"].as_str().filter(|_| parts.texts.is_empty()) {
            Some(text) => without_reminders(text),
            None => without_reminders(&joined("\n")),
        };
        return Some(js::trim(&text)).filter(|text| !text.is_empty()).map(|text| RawTurn::user(text, at_ms));
    }
    if row["type"] == "assistant" {
        let text = joined("\n\n");
        return Some(js::trim(&text)).filter(|text| !text.is_empty()).map(|text| RawTurn::assistant(text, at_ms));
    }
    // synthetic: only a Bridge peer frame is a turn, and only its body, never the header.
    peer_turn(data["text"].as_str()?, at_ms, phone_sessions)
}

fn peer_turn(text: &str, at_ms: f64, phone_sessions: &mut HashSet<String>) -> Option<RawTurn> {
    // The first line from `peerHeader` in bridge/src/delivery.ts, including the legacy format in older messages.
    static HEADER: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^Peer message(?: \S+)? from (?:([^,\[\]\r\n]+), )?sessionId (\S+)\r?\n"));
    static LEGACY_HEADER: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"^\[ASB Bridge peer message(?: \S+)? from (?:([^\n\r\u{2028}\u{2029}]+?), )?sessionId ([^\n]+?)\. [^\n]*\]\n",
        )
    });
    let found = HEADER.captures(text).or_else(|| LEGACY_HEADER.captures(text))?;
    let name = first_points(js::trim(found.get(1).map_or("", |name| name.as_str())), MAX_NAME);
    let name = if name.is_empty() { "Peer".to_owned() } else { name };
    if is_phone_name(&name) {
        phone_sessions.insert(js::trim(&found[2]).to_owned());
    }
    let body = &text[found[0].len()..];
    (!js::trim(body).is_empty()).then(|| RawTurn::peer(name, body, at_ms))
}

/// The deliver result of a send to an OpenCode session: the frame lands as a synthetic message, and a Phone receipt is dropped by design, so the write
/// proves no receipt: `unknown`, never `submitted`. A not-sent result stays as it is.
pub fn open_code_deliver_outcome(outcome: Value) -> Value {
    if outcome["outcome"] == "not-sent" { outcome } else { json!({ "outcome": "unknown" }) }
}
