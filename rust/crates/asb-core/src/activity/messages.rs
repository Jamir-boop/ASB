//! The message rows of the Bridge databases of this machine, and the merge of all messages over the machine group (`src/activity-messages.mjs`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

use super::claude_messages::{ClaudeMessage, ClaudeMessages};
use super::{ActivitySource, Direction, MessageStatus, compare_times};
use crate::data_cache::{mtime_ms, remember_bounded};
use crate::folder::read_dir_sorted;
use crate::js;
use crate::limits::MAX_ACTIVITY_MESSAGES;
use crate::message_text::{body_hash, message_body, message_text};
use crate::opencode::rows::Query;
use crate::path;
use crate::references::{is_token, is_uuid};
use crate::runtime_text::uninterrupted;
use crate::sqlite::{Row, query_sqlite_json};
use crate::usage::buckets::{Period, PeriodBuckets};

const DAY_MS: f64 = 86_400_000.0;
const KEEP_MS: f64 = 30.0 * DAY_MS;
const MAX_FILES: usize = 2_000;
/// A receipt can have an earlier time than its message, because the clocks of two machines differ.
const CLOCK_SKEW_MS: f64 = 120_000.0;
/// The messages of a member reply that have a text.
const REPLY_TEXTS: usize = 200;
pub const THREAD_SIZE: usize = 60;

/// Where the text of a message is. No body is kept in the scan cache.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Body {
    /// The text that a group member sent.
    pub text: Option<String>,
    pub claude: Option<Arc<ClaudeMessage>>,
    /// The Bridge databases that have the message.
    pub files: Vec<Arc<str>>,
    /// The ID of the message in `files`, when it is not its own one.
    pub text_id: Option<String>,
    pub hash: Option<String>,
}

/// A message as one machine saw it.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityRecord {
    pub id: String,
    pub from: Value,
    pub to: Value,
    pub at_ms: f64,
    pub status: MessageStatus,
    pub reason: &'static str,
    pub direction: Direction,
    /// The name of the other end, when its ID does not name a session.
    pub label: String,
    pub body: Body,
}

/// Contract 2.1: the status group of one bridge row. The Codex app-server host writes `accepted` into in rows.
pub fn status_group(status: &str, direction: Direction) -> MessageStatus {
    match status {
        "accepted" | "started" | "steered" | "delivered" => MessageStatus::Accepted,
        "socket-written" | "pending" => MessageStatus::Written,
        "submitting" if direction == Direction::In => MessageStatus::Written,
        "held" => MessageStatus::Held,
        "not-sent" | "refused" | "denied" | "dropped" | "expired" => MessageStatus::NotSent,
        _ => MessageStatus::Unknown,
    }
}

/// Contract 2.1: a fixed reason for a not-sent row; the status_reason text itself never goes out.
pub fn status_reason(status: &str, reason: &str) -> &'static str {
    match status {
        "refused" => "Refused",
        "denied" => "Denied",
        "dropped" => "Dropped",
        "expired" => "Expired",
        "not-sent" if reason.ends_with("is not reachable. Nothing sent.") => "Machine offline",
        "not-sent" if reason.starts_with("Message too large") => "Too large",
        "not-sent" if reason.starts_with("Too many messages") => "Rate limited",
        "not-sent" if reason.ends_with("refused the message. Nothing sent.") => "Refused",
        "not-sent" => "Not sent",
        _ => "",
    }
}

/// The messages of the Claude transcripts, as `LocalMessages` needs them.
pub trait TranscriptMessages: Send + Sync {
    /// The messages from `since_ms` of the enabled Claude sources, oldest first.
    fn records(&self, sources: &[ActivitySource], since_ms: f64) -> Vec<ClaudeMessage>;
    fn text(&self, message: &ClaudeMessage) -> Option<String>;
}

impl TranscriptMessages for ClaudeMessages {
    fn records(&self, sources: &[ActivitySource], since_ms: f64) -> Vec<ClaudeMessage> {
        self.records(sources, since_ms)
    }

    fn text(&self, message: &ClaudeMessage) -> Option<String> {
        self.text(message)
    }
}

/// A row of a Bridge database.
#[derive(Clone, Debug)]
struct BridgeRow {
    id: String,
    peer: String,
    direction: Direction,
    at_ms: f64,
    status: MessageStatus,
    reason: &'static str,
    hash: String,
}

/// The size and change time of a file.
type FileState = (u64, f64);

/// The message rows of one Bridge database from `since` (seconds), with the state of the file and its WAL.
struct KeptRows {
    signature: (FileState, Option<FileState>),
    since: f64,
    rows: Arc<Vec<BridgeRow>>,
}

/// The messages that need a text, by the ID of their row.
type Wanted<'a> = IndexMap<&'a str, Vec<(&'a str, &'a Body)>>;

struct BridgeFile {
    path: Arc<str>,
    owner: String,
}

/// The messages on this machine: the Bridge databases of its sources, and its Claude transcripts.
pub struct LocalMessages {
    open_code_state_dir: String,
    query: Query,
    claude: Option<Box<dyn TranscriptMessages>>,
    /// The rows of the last 30 days of each Bridge database. The oldest entry goes first.
    files: Mutex<IndexMap<Arc<str>, KeptRows>>,
}

impl LocalMessages {
    pub fn new(open_code_state_dir: impl Into<String>, claude: Option<Box<dyn TranscriptMessages>>) -> Self {
        let query = Box::new(|file: &str, sql: &str| query_sqlite_json(file, sql));
        Self::with_query(open_code_state_dir, claude, query)
    }

    /// `query` runs one statement on a database file.
    pub fn with_query(
        open_code_state_dir: impl Into<String>,
        claude: Option<Box<dyn TranscriptMessages>>,
        query: Query,
    ) -> Self {
        Self { open_code_state_dir: open_code_state_dir.into(), query, claude, files: Mutex::default() }
    }

    /// The Bridge folders of the enabled sources: Codex and Claude homes, and the OpenCode bridge state folder.
    fn bridge_files(&self, sources: &[ActivitySource]) -> Vec<BridgeFile> {
        let folders: IndexSet<String> = sources
            .iter()
            .filter(|source| source.enabled)
            .map(|source| if source.provider == "opencode" { &self.open_code_state_dir } else { &source.data_dir })
            .map(|folder| path::join(&[folder, "plugin-state", "asb-bridge"]))
            .collect();
        let files = folders.iter().flat_map(|folder| {
            read_dir_sorted(folder).unwrap_or_default().into_iter().filter_map(|name| {
                let owner = name.strip_suffix(".sqlite").filter(|owner| is_uuid(owner))?;
                Some(BridgeFile { path: path::join(&[folder, &name]).into(), owner: owner.to_owned() })
            })
        });
        files.collect()
    }

    fn read_rows(&self, file: &Arc<str>, since_ms: f64) -> Result<Arc<Vec<BridgeRow>>, ReadError> {
        let state = |file: &str| uninterrupted(|| fs::metadata(file)).map(|info| (info.len(), mtime_ms(&info)));
        let signature = (state(file)?, state(&format!("{file}-wal")).ok());
        if signature.0.1.max(signature.1.map_or(0.0, |wal| wal.1)) < since_ms {
            return Ok(Arc::default());
        }
        let since = (since_ms / 1000.0).floor();
        let files = || self.files.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = files().get(file).filter(|kept| kept.signature == signature && kept.since <= since) {
            return Ok(kept.rows.clone());
        }
        let columns = (self.query)(file, "pragma table_info(messages);")?;
        let has = |name: &str| columns.iter().any(|row| row["name"] == name);
        let mut rows = Vec::new();
        if ["id", "peer_id", "direction", "status", "created_at"].into_iter().all(has) {
            let reason = if has("status_reason") { "status_reason" } else { "'' as status_reason" };
            // A file with no kind column has only messages.
            let kind = if has("kind") { " and kind = 'message'" } else { "" };
            let since = js::number_text(since);
            let sql = format!(
                "select id, peer_id, direction, status, text, {reason}, created_at
        from messages where created_at >= {since}{kind};"
            );
            rows = (self.query)(file, &sql)?.iter().filter_map(bridge_row).collect();
        }
        let rows = Arc::new(rows);
        remember_bounded(&mut files(), file.clone(), KeptRows { signature, since, rows: rows.clone() }, MAX_FILES);
        Ok(rows)
    }

    /// This machine's records since `since_ms`: one per message ID from all its rows. The receiver row gives the status, the sender row the time.
    pub fn read(&self, sources: &[ActivitySource], since_ms: f64, now_ms: f64) -> Vec<ActivityRecord> {
        #[derive(Default)]
        struct Sides {
            received: Option<(BridgeRow, String)>,
            sent: Option<(BridgeRow, String)>,
            files: Vec<Arc<str>>,
        }
        let mut by_id: IndexMap<String, Sides> = IndexMap::new();
        for BridgeFile { path, owner } in self.bridge_files(sources) {
            let rows = self.read_rows(&path, now_ms - KEEP_MS).unwrap_or_default();
            for row in rows.iter().filter(|row| row.at_ms >= since_ms) {
                let sides = by_id.entry(row.id.clone()).or_default();
                let side = if row.direction == Direction::Out { &mut sides.sent } else { &mut sides.received };
                side.get_or_insert_with(|| (row.clone(), owner.clone()));
                sides.files.push(path.clone());
            }
        }
        let bridge = by_id.into_iter().filter_map(|(id, Sides { received, sent, files })| {
            let direction = match (&received, &sent) {
                (Some(_), Some(_)) => Direction::Both,
                (Some(_), None) => Direction::In,
                _ => Direction::Out,
            };
            let (from, to) = match (&sent, &received) {
                (Some((row, owner)), _) => (owner.clone(), row.peer.clone()),
                (None, Some((row, owner))) => (row.peer.clone(), owner.clone()),
                (None, None) => return None,
            };
            let (first, _) = sent.as_ref().or(received.as_ref())?;
            let (last, _) = received.as_ref().or(sent.as_ref())?;
            Some(ActivityRecord {
                id,
                from: from.into(),
                to: to.into(),
                at_ms: first.at_ms,
                status: last.status,
                reason: last.reason,
                direction,
                label: String::new(),
                body: Body { hash: Some(first.hash.clone()), files, ..Body::default() },
            })
        });
        let claude = self.claude.iter().flat_map(|claude| claude.records(sources, since_ms)).map(|message| {
            let hash = Some(message.hash.clone());
            ActivityRecord {
                id: message.id.clone(),
                from: message.from.clone(),
                to: message.to.clone(),
                at_ms: message.at_ms,
                status: message.status,
                reason: message.reason,
                direction: message.direction,
                label: message.label.clone(),
                body: Body { claude: Some(Arc::new(message)), hash, ..Body::default() },
            }
        });
        bridge.chain(claude).collect()
    }

    /// Reads only the requested bodies.
    fn texts_for<'a>(&self, items: impl Iterator<Item = (&'a str, &'a Body)>) -> HashMap<&'a str, String> {
        let mut texts = HashMap::new();
        let mut by_file: IndexMap<&str, Wanted> = IndexMap::new();
        for (id, body) in items {
            let read =
                body.claude.as_ref().zip(self.claude.as_ref()).and_then(|(message, claude)| claude.text(message));
            if let Some(text) = read.or_else(|| body.text.clone()) {
                texts.insert(id, text);
            }
            let row_id = body.text_id.as_deref().unwrap_or(id);
            for file in &body.files {
                by_file.entry(file).or_default().entry(row_id).or_default().push((id, body));
            }
        }
        for (file, wanted) in &by_file {
            let ids: Vec<String> = wanted.keys().filter(|id| is_token(id)).map(|id| format!("'{id}'")).collect();
            let sql = format!("select id, text from messages where id in ({});", ids.join(","));
            for row in (self.query)(file, &sql).unwrap_or_default() {
                let (Some(row_id), Some(text)) = (row["id"].as_str(), row["text"].as_str()) else { continue };
                let hash = body_hash(message_body(text));
                for (id, body) in wanted.get(row_id).into_iter().flatten() {
                    if body.hash.as_ref().is_none_or(|wanted| *wanted == hash) {
                        texts.insert(id, message_text(text));
                    }
                }
            }
        }
        texts
    }

    /// The records of this machine as a group member gets them, oldest first: the newest ones with their text.
    pub fn records_with_texts(&self, mut records: Vec<ActivityRecord>) -> Vec<Value> {
        records.sort_by(|left, right| by_time((left.at_ms, &left.id), (right.at_ms, &right.id)));
        let records = newest(&records, MAX_ACTIVITY_MESSAGES);
        let texts =
            self.texts_for(newest(records, REPLY_TEXTS).iter().map(|record| (record.id.as_str(), &record.body)));
        let values = records.iter().map(|record| {
            json!({
                "id": record.id,
                "from": record.from,
                "to": record.to,
                "atMs": js::number(record.at_ms),
                "status": record.status.name(),
                "reason": record.reason,
                "direction": record.direction.name(),
                "hash": record.body.hash,
                "label": record.label,
                "text": texts.get(record.id.as_str()),
            })
        });
        values.collect()
    }
}

/// A Bridge database that cannot be read now has no messages.
struct ReadError;

impl From<io::Error> for ReadError {
    fn from(_: io::Error) -> Self {
        Self
    }
}

impl From<rusqlite::Error> for ReadError {
    fn from(_: rusqlite::Error) -> Self {
        Self
    }
}

fn bridge_row(row: &Row) -> Option<BridgeRow> {
    let direction = Direction::from_name(row["direction"].as_str()?).filter(|side| *side != Direction::Both)?;
    let created_at = js::number_of(&row["created_at"]);
    let status = row["status"].as_str().unwrap_or_default();
    let text = if row["text"].is_null() { "".into() } else { js::string_of(&row["text"]) };
    Some(BridgeRow {
        id: row["id"].as_str().filter(|id| is_token(id))?.to_owned(),
        peer: row["peer_id"].as_str().filter(|id| is_uuid(id))?.to_owned(),
        direction,
        at_ms: Some(created_at).filter(|at| at.is_finite())? * 1000.0,
        status: status_group(status, direction),
        reason: status_reason(status, row["status_reason"].as_str().unwrap_or_default()),
        hash: body_hash(message_body(&text)),
    })
}

/// `items.slice(-count)`
fn newest<T>(items: &[T], count: usize) -> &[T] {
    &items[items.len().saturating_sub(count)..]
}

fn by_time(left: (f64, &str), right: (f64, &str)) -> Ordering {
    compare_times(left.0, right.0).then_with(|| js::utf16_compare(left.1, right.1))
}

/// This machine in the group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Machine {
    pub machine_id: String,
    pub name: String,
}

/// A row of the dashboard as the seat of a session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeatRow {
    pub title: String,
    pub provider: String,
    /// The machine of a member row (`remote`).
    pub remote_machine_id: Option<String>,
}

/// What the merge needs of the dashboard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageBoard {
    /// The rows by row ID.
    pub rows: HashMap<String, SeatRow>,
    /// The row ID for each native session key (`rowKeyLookup` of `src/machine-peers.mjs`), without the keys that name more than one row.
    pub row_keys: HashMap<String, String>,
}

/// The activity reply of a group member after its check (`validActivity`).
#[derive(Clone, Debug, PartialEq)]
pub struct MemberActivity {
    pub machine_id: String,
    pub name: String,
    /// `online` or `offline`
    pub state: String,
    pub last_report_at_ms: f64,
    pub messages: Vec<ActivityRecord>,
}

/// The messages of a thread.
#[derive(Clone, Debug, PartialEq)]
pub enum ThreadFilter {
    /// Between two seats.
    Pair(String, String),
    /// From or to one seat.
    Seat(String),
    Status(MessageStatus),
    /// All messages, or those with `from <= at_ms < to`.
    All(Option<(f64, f64)>),
}

/// All records of the period over the group.
pub struct Activity<'a> {
    pub period: Period,
    pub now_ms: i64,
    pub buckets: PeriodBuckets,
    pub machine: Machine,
    pub board: MessageBoard,
    /// The records of this machine; the ones before the period do not count.
    pub local: &'a [ActivityRecord],
    pub members: Vec<MemberActivity>,
}

/// A record of all machines that saw it.
struct Merged {
    record: ActivityRecord,
    from_origin: Arc<str>,
    to_origin: Arc<str>,
    from_label: String,
    to_label: String,
    sender: bool,
    receiver: bool,
}

/// A message between two seats.
struct SeatMessage {
    from: String,
    to: String,
    from_label: String,
    to_label: String,
    record: ActivityRecord,
}

impl SeatMessage {
    fn to_value(&self) -> Value {
        let record = &self.record;
        json!({
            "id": record.id,
            "from": self.from,
            "to": self.to,
            "atMs": js::number(record.at_ms),
            "status": record.status.name(),
            "reason": record.reason,
        })
    }
}

const UNKNOWN: &str = "unknown:";

impl Merged {
    fn new(record: ActivityRecord, origin: &Arc<str>) -> Self {
        let (from_origin, to_origin) = (origin.clone(), origin.clone());
        let (from_label, to_label) = (String::new(), String::new());
        Self { record, from_origin, to_origin, from_label, to_label, sender: false, receiver: false }
    }

    /// Takes the side that this record of the message has. The receiver gives the status, the sender the time.
    fn add_side(&mut self, item: &ActivityRecord, origin: &Arc<str>) {
        let record = &mut self.record;
        if item.direction != Direction::Out && !self.receiver {
            record.to = item.to.clone();
            self.to_origin = origin.clone();
            self.from_label = item.label.clone();
            (record.status, record.reason) = (item.status, item.reason);
            self.receiver = true;
        }
        if item.direction != Direction::In && !self.sender {
            record.from = item.from.clone();
            self.from_origin = origin.clone();
            self.to_label = item.label.clone();
            record.at_ms = item.at_ms;
            self.sender = true;
        }
    }

    fn add_body(&mut self, body: &Body) {
        let own = &mut self.record.body;
        if body.claude.is_some() {
            own.claude = body.claude.clone();
        }
        if own.text.is_none() {
            own.text = body.text.clone();
        }
        own.files.extend(body.files.iter().cloned());
    }
}

/// Joins the message that one machine sent with the one that another received under its own ID: the same text hash in the time window.
fn pair(merged: &mut Vec<Merged>, seat: impl Fn(&Value, &str) -> String) {
    let mut free: HashMap<String, Vec<usize>> = HashMap::new();
    let mut received = Vec::new();
    let seats: Vec<String> = merged.iter().map(|item| seat(&item.record.from, &item.from_origin)).collect();
    for (index, item) in merged.iter().enumerate() {
        let Some(hash) = item.record.body.hash.as_ref().filter(|hash| !hash.is_empty()) else { continue };
        if item.sender && !item.receiver {
            free.entry(hash.clone()).or_default().push(index);
        } else if item.receiver && !item.sender {
            received.push((index, hash.clone()));
        }
    }
    let mut joined = HashSet::new();
    for (index, hash) in received {
        let Some(senders) = free.get_mut(&hash) else { continue };
        let (at_ms, from) = (merged[index].record.at_ms, &seats[index]);
        let found = senders.iter().rposition(|sender| {
            let sent_at_ms = merged[*sender].record.at_ms;
            let sender = &seats[*sender];
            // Two senders can send the same text in the window: a known sender must match.
            sent_at_ms <= at_ms + CLOCK_SKEW_MS
                && at_ms <= sent_at_ms + DAY_MS
                && (sender == from || sender.starts_with(UNKNOWN) || from.starts_with(UNKNOWN))
        });
        let Some(found) = found else { continue };
        let receipt = &merged[index];
        let (to, to_origin, from_label) =
            (receipt.record.to.clone(), receipt.to_origin.clone(), receipt.from_label.clone());
        let (id, body) = (receipt.record.id.clone(), receipt.record.body.clone());
        let sent = &mut merged[senders.remove(found)];
        (sent.record.to, sent.to_origin, sent.from_label) = (to, to_origin, from_label);
        (sent.record.status, sent.record.reason, sent.receiver) = (MessageStatus::Accepted, "", true);
        let own = &mut sent.record.body;
        own.claude = own.claude.take().or(body.claude);
        own.text = own.text.take().or(body.text);
        if own.files.is_empty() && !body.files.is_empty() {
            (own.files, own.text_id) = (body.files, Some(id));
        }
        joined.insert(index);
    }
    let mut index = 0;
    merged.retain(|_| {
        index += 1;
        !joined.contains(&(index - 1))
    });
}

impl Activity<'_> {
    fn start_ms(&self) -> f64 {
        self.buckets.starts_ms.first().copied().unwrap_or_default()
    }

    /// The messages of the period mapped to seats, oldest first.
    fn messages(&self) -> Vec<SeatMessage> {
        let start_ms = self.start_ms();
        let mut records: IndexMap<&str, Merged> = IndexMap::new();
        let own: Arc<str> = self.machine.machine_id.as_str().into();
        let local = self.local.iter().filter(|item| item.at_ms >= start_ms).map(|item| (item, own.clone()));
        let members = self.members.iter().flat_map(|member| {
            let origin: Arc<str> = member.machine_id.as_str().into();
            member.messages.iter().map(move |item| (item, origin.clone()))
        });
        for (item, origin) in local.chain(members) {
            match records.get_mut(item.id.as_str()) {
                Some(merged) => {
                    merged.add_side(item, &origin);
                    merged.add_body(&item.body);
                }
                None => {
                    let mut merged = Merged::new(item.clone(), &origin);
                    merged.add_side(item, &origin);
                    records.insert(&item.id, merged);
                }
            }
        }
        let seat = |key: &Value, origin: &str| {
            let row_id = key.as_str().and_then(|key| self.board.row_keys.get(key));
            match row_id.filter(|row_id| !row_id.is_empty() && self.board.rows.contains_key(*row_id)) {
                Some(row_id) => row_id.clone(),
                None => format!("{UNKNOWN}{origin}"),
            }
        };
        let sort = |merged: &mut Vec<Merged>| {
            merged.sort_by(|left, right| {
                by_time((left.record.at_ms, &left.record.id), (right.record.at_ms, &right.record.id))
            });
        };
        let mut merged: Vec<Merged> = records.into_values().collect();
        sort(&mut merged);
        pair(&mut merged, seat);
        merged.retain(|item| item.record.at_ms >= start_ms);
        let messages = merged.into_iter().map(|item| {
            let (from, to) = (seat(&item.record.from, &item.from_origin), seat(&item.record.to, &item.to_origin));
            let label = |seat: &str, label: String| if seat.starts_with(UNKNOWN) { label } else { String::new() };
            SeatMessage {
                from_label: label(&from, item.from_label),
                to_label: label(&to, item.to_label),
                from,
                to,
                record: item.record,
            }
        });
        messages.collect()
    }

    fn machines(&self) -> Vec<Value> {
        let own = json!({
            "machineId": self.machine.machine_id, "name": self.machine.name, "self": true, "state": "local", "lastReportAtMs": 0,
        });
        let members = self.members.iter().map(|member| {
            json!({
                "machineId": member.machine_id,
                "name": member.name,
                "self": false,
                "state": member.state,
                "lastReportAtMs": js::number(member.last_report_at_ms),
            })
        });
        std::iter::once(own).chain(members).collect()
    }

    /// Contract 2.1 seats: every endpoint, in machine order, then by title and ID inside a machine.
    fn seats(&self, messages: &[SeatMessage]) -> Vec<Value> {
        struct Seat<'a> {
            id: &'a str,
            title: &'a str,
            app: &'static str,
            machine_id: &'a str,
            machine: usize,
            sort_title: String,
        }
        let mut machines: HashMap<&str, usize> = HashMap::from([(self.machine.machine_id.as_str(), 0)]);
        machines.extend(self.members.iter().enumerate().map(|(index, member)| (member.machine_id.as_str(), index + 1)));
        let ids: IndexSet<&str> =
            messages.iter().flat_map(|message| [message.from.as_str(), message.to.as_str()]).collect();
        let mut seats: Vec<Seat> = ids
            .into_iter()
            .map(|id| {
                let (title, app, machine_id) = match self.board.rows.get(id) {
                    Some(row) => {
                        let machine_id = row.remote_machine_id.as_ref().unwrap_or(&self.machine.machine_id);
                        (row.title.as_str(), app_of(&row.provider), machine_id.as_str())
                    }
                    None => ("Other sessions", "", id.strip_prefix(UNKNOWN).unwrap_or(id)),
                };
                let machine = machines.get(machine_id).copied().unwrap_or(self.members.len() + 1);
                Seat { id, title, app, machine_id, machine, sort_title: title.to_lowercase() }
            })
            .collect();
        seats.sort_by(|left, right| {
            left.machine
                .cmp(&right.machine)
                .then_with(|| js::utf16_compare(left.machine_id, right.machine_id))
                .then_with(|| js::utf16_compare(&left.sort_title, &right.sort_title))
                .then_with(|| js::utf16_compare(left.id, right.id))
        });
        let mut counts: HashMap<&str, usize> = HashMap::new();
        let values = seats.iter().map(|seat| {
            let count = counts.entry(seat.machine_id).or_default();
            *count += 1;
            json!({
                "id": seat.id, "title": seat.title, "app": seat.app, "machineId": seat.machine_id, "order": *count - 1,
            })
        });
        values.collect()
    }

    /// No body is read and no message has text: the texts show only in a thread. Without `with_labels` (the phone gateway), no message has labels
    /// either.
    pub fn report(&self, with_labels: bool) -> Value {
        let messages = self.messages();
        let kept = newest(&messages, MAX_ACTIVITY_MESSAGES);
        let values = kept.iter().map(|message| {
            let mut value = message.to_value();
            let body = &message.record.body;
            value["local"] = (!body.files.is_empty() || body.claude.is_some()).into();
            if with_labels {
                value["fromLabel"] = message.from_label.as_str().into();
                value["toLabel"] = message.to_label.as_str().into();
            }
            value
        });
        let starts: Vec<Value> = self.buckets.starts_ms.iter().map(|start| js::number(*start)).collect();
        json!({
            "period": self.period.name(),
            "nowMs": self.now_ms,
            "buckets": { "unit": self.buckets.unit.name(), "startsMs": starts, "endMs": js::number(self.buckets.end_ms) },
            "machines": self.machines(),
            "seats": self.seats(kept),
            "messages": values.collect::<Vec<_>>(),
            "truncated": kept.len() < messages.len(),
        })
    }

    /// One pair, one session, one status group, or all messages: the newest `limit` messages oldest first, the total, and the text of each. `None` when
    /// the span of `ThreadFilter::All` is not inside the period.
    pub fn thread(&self, local: &LocalMessages, filter: &ThreadFilter, limit: usize) -> Option<Value> {
        if let ThreadFilter::All(Some((from, to))) = *filter
            && !(self.start_ms() <= from && from < to && to <= self.buckets.end_ms)
        {
            return None;
        }
        let mut messages = self.messages();
        messages.retain(|message| match filter {
            ThreadFilter::Pair(a, b) => {
                (message.from == *a && message.to == *b) || (message.from == *b && message.to == *a)
            }
            ThreadFilter::Seat(seat) => message.from == *seat || message.to == *seat,
            ThreadFilter::Status(status) => message.record.status == *status,
            ThreadFilter::All(None) => true,
            ThreadFilter::All(Some((from, to))) => (*from..*to).contains(&message.record.at_ms),
        });
        let shown = newest(&messages, limit);
        let texts = local.texts_for(shown.iter().map(|message| (message.record.id.as_str(), &message.record.body)));
        let values = shown.iter().map(|message| {
            let mut value = message.to_value();
            value["fromLabel"] = message.from_label.as_str().into();
            value["toLabel"] = message.to_label.as_str().into();
            value["text"] = texts.get(message.record.id.as_str()).map(String::as_str).into();
            value
        });
        Some(json!({ "total": messages.len(), "messages": values.collect::<Vec<_>>() }))
    }
}

fn app_of(provider: &str) -> &'static str {
    match provider {
        "codex" => "codex",
        "claude-desktop-code" => "claude",
        "opencode" => "opencode",
        _ => "",
    }
}
