//! The messages of the board, the phones, and the other machines to a session, and the notes of the phone messages that agy dropped.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use asb_core::agy::mailbox::{AGY_MAILBOX_TTL_MS, safe_agy_text};
use asb_core::agy::screen::{AGY_NO_FORM, AGY_QUESTION_OPEN};
use asb_core::js::{Lossless, Units, is_white_space};
use asb_core::limits::{CONNECTOR_LINE, is_connector_device};
use asb_core::local_http::BodyError;
use asb_core::machine_group::{has_fields, object, text, text_of};
use asb_core::phone_files::{
    ClaimedFile, FILE_IN_FLIGHT, FILE_MISSING, FILE_TOO_LARGE, FOLDER_FULL, FileClaim, INVALID_FILE,
    MAX_FILES_PER_MESSAGE, TOO_MANY_FILES, UPLOAD_SLOW, format_attachment_size, valid_file_id,
};
use asb_core::platform::Platform;
use asb_core::process::random_uuid;
use asb_core::row::{Row, key};
use asb_core::uri::decode_component;
use indexmap::IndexMap;
use sha2::{Digest, Sha256};

use crate::HttpError;
use crate::gateway::{PeerReply, Right};
use crate::group::{MemberMessage, PeerDevice};
use crate::http::JsonError;
use crate::relay::checks::Outcome;
use crate::targets::{Binding, NATIVE_UNAVAILABLE, NATIVE_UNAVAILABLE_LINUX};

use super::list::{device_id, is_on};
use super::routes::{Answer, Exchange};
use super::settings::{has_keys, is_true};
use super::{BindRefusal, Inner, PhoneMessage, RowBind, blocking, refusal};

/// The 404 of a route whose switch is off.
pub(super) const SWITCH_OFF: &str = "Route is not available.";
pub(super) const NO_RELAY: &str = "Cannot send now: the ASB message relay is not running on the PC.";
const INVALID: &str = "Invalid message.";
const BODY_TOO_LARGE: &str = "Request body too large.";
const NOT_LIVE: &str = "Open the session on the PC to send a message.";
const AMBIGUOUS: &str = "Two session lists on this PC name this session. ASB cannot tell which one gets the message.";
const TOO_MANY: &str = "Too many messages. Try again in a minute.";
const NOT_ROW: &str = "This session cannot get messages from the phone.";
const TOO_LONG: &str = "The message is too long.";
const IN_FLIGHT: &str = "This message is being sent.";
const NOT_CONFIRMED: &str = "Not confirmed. Try again: the session gets it only once.";
const CANNOT_SEND: &str = "Cannot send now. Try again on the PC.";

/// The end of the line that names the AI account of a connector message.
const CONNECTOR_END: &str = " through ASB. It is an AI account, not the owner.";
const CONNECTOR_REPLY: &str = " When you reply, also leave a response for this account in its ASB inbox.]";

/// The messages of one device in `WINDOW_MS`.
const DEVICE_LIMIT: usize = 20;
const WINDOW_MS: i64 = 60_000;
const MAX_DEVICES: usize = 256;
/// A phone can ask again for the result of a message in this time.
const RETRY_MS: i64 = 10 * 60_000;
/// The messages of 64 busy phones.
const MAX_RECORDS: usize = 64 * DEVICE_LIMIT * (RETRY_MS / WINDOW_MS) as usize;
/// The time of a bind and the write after it.
const BIND_MS: i64 = 10_000;
const NOTE_TTL_MS: i64 = 24 * 60 * 60_000;
const MAX_NOTES: usize = 5;
const MAX_AGY_SENDS: usize = 1024;
const PREVIEW_POINTS: usize = 60;

/// The message and file errors that this machine shows from the reply of a member.
fn is_member_text(status: u16, error: &str) -> bool {
    let known: &[&str] = match status {
        400 => &[INVALID, INVALID_FILE, FILE_MISSING],
        404 => &[SWITCH_OFF],
        408 => &[UPLOAD_SLOW],
        409 => &[
            AMBIGUOUS,
            NATIVE_UNAVAILABLE,
            NATIVE_UNAVAILABLE_LINUX,
            NOT_LIVE,
            NOT_ROW,
            NO_RELAY,
            CANNOT_SEND,
            FILE_IN_FLIGHT,
            AGY_NO_FORM,
            AGY_QUESTION_OPEN,
        ],
        413 => &[TOO_LONG, BODY_TOO_LARGE, FILE_TOO_LARGE],
        429 => &[TOO_MANY, TOO_MANY_FILES],
        507 => &[FOLDER_FULL],
        _ => &[],
    };
    known.contains(&error)
}

/// `undelivered`: the notes of each row by its ID, the newest first.
pub(super) type DropNotes = HashMap<String, Vec<Lossless>>;

/// A message of a row: the row ID and the message ID.
type MessageKey = (String, String);

/// Marks with their times, in the order of the writes.
struct Records<T>(IndexMap<MessageKey, (i64, T)>);

impl<T> Default for Records<T> {
    fn default() -> Self {
        Self(IndexMap::new())
    }
}

impl<T> Records<T> {
    /// Only the old records at the start go away here. The clock can move back between two writes, so the asked one is checked too.
    fn get(&mut self, key: &MessageKey, now_ms: i64) -> Option<&T> {
        let is_old = |(at_ms, _): &(i64, T)| now_ms - at_ms >= RETRY_MS;
        let old = self.0.values().take_while(|record| is_old(record)).count();
        self.0.drain(..old);
        if self.0.get(key).is_some_and(is_old) {
            self.0.shift_remove(key);
        }
        self.0.get(key).map(|(_, record)| record)
    }

    fn put(&mut self, key: MessageKey, now_ms: i64, record: T) {
        self.0.shift_remove(&key);
        self.0.insert(key, (now_ms, record));
        while self.0.len() > MAX_RECORDS {
            self.0.shift_remove_index(0);
        }
    }
}

/// One counted message with its time. A refund takes back exactly this one.
type Attempt = Rc<i64>;

/// A message to agy, for the note when agy drops it. It never has the framed message or the path of a file.
struct AgySend {
    thread_id: String,
    preview: Units,
    expires_at_ms: i64,
}

#[derive(Default)]
pub(super) struct Messages {
    /// The messages that went out. One to another machine is here only with files, with its device.
    sent: Records<Option<String>>,
    /// A message that goes out now can still fail, so it is not in `sent`.
    in_flight: Records<()>,
    member_in_flight: HashSet<MessageKey>,
    attempts: IndexMap<String, Vec<Attempt>>,
    agy_sends: IndexMap<String, AgySend>,
    notes: Rc<DropNotes>,
}

impl Messages {
    /// The messages of a device in the last minute.
    fn window(&mut self, device_id: &str, now_ms: i64) -> &mut Vec<Attempt> {
        if self.attempts.len() >= MAX_DEVICES && !self.attempts.contains_key(device_id) {
            self.attempts.shift_remove_index(0);
        }
        let attempts = self.attempts.entry(device_id.to_owned()).or_default();
        attempts.retain(|at_ms| **at_ms > now_ms - WINDOW_MS);
        attempts
    }

    fn is_full(&mut self, device_id: &str, now_ms: i64) -> bool {
        self.window(device_id, now_ms).len() >= DEVICE_LIMIT
    }

    /// `None`: the device sent too many.
    fn count(&mut self, device_id: &str, now_ms: i64) -> Option<Attempt> {
        let attempts = self.window(device_id, now_ms);
        if attempts.len() >= DEVICE_LIMIT {
            return None;
        }
        let attempt = Rc::new(now_ms);
        attempts.push(attempt.clone());
        Some(attempt)
    }

    fn refund(&mut self, device_id: &str, attempt: &Attempt) {
        if let Some(attempts) = self.attempts.get_mut(device_id) {
            attempts.retain(|other| !Rc::ptr_eq(other, attempt));
        }
    }
}

/// Who sends a message or an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Caller {
    /// A program of this machine: it has no header of the phone gateway.
    Board,
    Phone,
    /// Another machine, which checked the rights of its phone.
    Member,
}

impl Caller {
    pub fn of(exchange: &Exchange) -> Self {
        if exchange.request.header("x-asb-phone-device-id").is_some() { Self::Phone } else { Self::Board }
    }
}

struct Sender {
    caller: Caller,
    device: PeerDevice,
    /// The owner of the uploaded files: the device, or a name for the phone of another machine.
    file_owner: String,
    /// A board of another machine: the message switch of this one does not count.
    is_peer_board: bool,
}

/// `answerDevice(headers)`: the gateway sets both headers itself.
pub(super) fn device_of(exchange: &Exchange) -> PeerDevice {
    let name = exchange.request.header("x-asb-phone-device-name").and_then(|name| decode_component(&name));
    let name: String = name.map_or_else(|| "phone".to_owned(), |name| name.chars().take(256).collect());
    PeerDevice { id: device_id(exchange), name: (&*name).into() }
}

/// `[\x00-\x08\x0b-\x1f\x7f]`: a control character that is no newline and no tab.
pub(super) fn has_bad_control(text: &Units) -> bool {
    text.as_slice().iter().any(|unit| matches!(unit, 0..=8 | 0x0b..=0x1f | 0x7f))
}

/// The number of code points. A lone surrogate is one.
pub(super) fn point_count(text: &Units) -> usize {
    char::decode_utf16(text.as_slice().iter().copied()).count()
}

/// A checked body.
struct Message {
    id: String,
    text: Units,
    points: usize,
    files: Vec<String>,
}

impl Message {
    /// `{ messageId, text, files? }`: 32 lower-case hex digits, a text, and 1 to 4 file IDs.
    fn read(body: &Lossless) -> Result<Self, PeerReply> {
        let invalid = || refusal(400, INVALID);
        let id = text_of(body.get("messageId")).filter(|id| valid_file_id(id));
        let (Some(id), Some(Lossless::String(text)), true) =
            (id, body.get("text"), has_keys(body, &["messageId", "text"], &["files"]))
        else {
            return Err(invalid());
        };
        let text = text.replace_all("\r\n", "\n").replace_all("\r", "\n");
        if has_bad_control(&text) {
            return Err(invalid());
        }
        let files = body.get("files").map_or(Some(Vec::new()), file_ids).ok_or_else(invalid)?;
        let text = text.trim();
        let points = point_count(&text);
        if points > 12_000 {
            return Err(refusal(413, TOO_LONG));
        }
        if points == 0 && files.is_empty() {
            return Err(invalid());
        }
        Ok(Self { id, text, points, files })
    }

    /// The start of the text for a note.
    fn preview(&self) -> Units {
        let is_space = |unit: &u16| char::from_u32(u32::from(*unit)).is_some_and(is_white_space);
        let units = self.text.as_slice();
        let is_cut = self.points > PREVIEW_POINTS;
        let length = |char: Result<char, _>| char.map_or(1, char::len_utf16);
        let shown = if is_cut { PREVIEW_POINTS - 3 } else { self.points };
        let end = char::decode_utf16(units.iter().copied()).take(shown).map(length).sum();
        let (head, rest) = units.split_at(end);
        let mut words: Vec<&[u16]> = head.split(is_space).filter(|word| !word.is_empty()).collect();
        // The cut is in a word: that word goes away, but not the only one.
        if is_cut && words.len() > 1 && !head.last().is_some_and(is_space) && !rest.first().is_some_and(is_space) {
            words.pop();
        }
        Units::from(words.join(&u16::from(b' '))).between("", if is_cut { "..." } else { "" })
    }

    /// The text with a line for each file before it (`phoneMessagePrompt`).
    fn prompt(&self, files: &[ClaimedFile]) -> Units {
        let line = |file: &ClaimedFile| {
            format!("Attached file: {} ({}, {})", file.path, file.name, format_attachment_size(file.size))
        };
        let lines = files.iter().map(line).collect::<Vec<_>>().join("\n");
        if files.is_empty() {
            self.text.clone()
        } else if self.text.is_empty() {
            (&*lines).into()
        } else {
            self.text.between(&format!("{lines}\n"), "")
        }
    }
}

fn file_ids(files: &Lossless) -> Option<Vec<String>> {
    let Lossless::Array(files) = files else { return None };
    let ids: Vec<String> = files.iter().filter_map(|id| text_of(Some(id)).filter(|id| valid_file_id(id))).collect();
    let is_unique = ids.iter().collect::<HashSet<_>>().len() == files.len();
    (is_unique && (1..=MAX_FILES_PER_MESSAGE).contains(&files.len())).then_some(ids)
}

/// The message of a connector device is from a cloud AI account and not from the owner: its last line names the account and says where the reply goes. A
/// line of the older format at the start moves to the end.
fn with_connector_line(prompt: &Units, device_name: &str) -> Units {
    let units = prompt.as_slice();
    let first_line = units.split(|unit| *unit == u16::from(b'\n')).next().unwrap_or_default();
    let (start, end) = (Units::from(CONNECTOR_LINE), Units::from(&*format!("{CONNECTOR_END}]")));
    // The account has at least one character.
    let account = start.len() + 1;
    let old_end = first_line.starts_with(start.as_slice()).then(|| {
        let after = first_line.get(account..)?;
        after.windows(end.len()).rposition(|part| part == end.as_slice()).map(|at| account + at + end.len())
    });
    let (text, line) = match old_end.flatten() {
        Some(end) => {
            let rest = &units[end..];
            let rest = rest.strip_prefix(&[u16::from(b'\n')]).unwrap_or(rest);
            (rest, units[..end - 1].to_vec())
        }
        None => {
            let line = format!("{CONNECTOR_LINE}{device_name}{CONNECTOR_END}");
            (units, line.encode_utf16().collect())
        }
    };
    let input = [text, line.as_slice()].join(&u16::from(b'\n'));
    Units::from(input).between("", CONNECTOR_REPLY)
}

/// The session ID of a phone, which is a version 4 UUID made of the device ID.
fn phone_session_id(device_id: &str) -> String {
    let digest = Sha256::digest(format!("phone\0{device_id}"));
    let mut hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex.replace_range(12..13, "4");
    hex.replace_range(16..17, "8");
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

fn sent() -> PeerReply {
    PeerReply { status: 200, body: object([("sent", Lossless::Bool(true))]) }
}

/// Another app than Claude: its row takes messages through its ASB Bridge.
fn is_bridge_row(row: &Row) -> bool {
    let is_kind = match row.text(key::PROVIDER) {
        "opencode" | "codex" | "pi" | "mcode" => true,
        "antigravity" => !row.flag("isSubagent"),
        _ => false,
    };
    is_kind && !is_on(row, key::ARCHIVED) && !is_on(row, key::REMOTE_CACHE)
}

fn takes_messages(row: &Row) -> bool {
    let is_claude = row.text(key::PROVIDER) == "claude-desktop-code";
    let surface = row.text(key::SURFACE);
    is_bridge_row(row) || is_claude && (surface == "app" || surface == "cli" && row.flag(key::CHAT))
}

/// agy and mcode take a message as keys or from a file, with a limit of its size.
fn is_typed_row(row: &Row) -> bool {
    matches!(row.text(key::PROVIDER), "antigravity" | "mcode") && is_bridge_row(row)
}

impl Inner {
    // The steps that a message and a next-step answer have in common.

    /// The live target of the row now. The message has the same ID as its binding, because the relay refuses another one.
    pub(super) async fn bind(&self, row: &Row, message_id: &str) -> Result<Binding, BindRefusal> {
        let unavailable = BindRefusal { code: "target-unavailable", message: None };
        let bind_row = self.options.bind_row.as_ref().ok_or(unavailable)?;
        let (reference, message_id) = (row.text(key::REFERENCE).to_owned(), message_id.to_owned());
        bind_row(RowBind { reference, message_id, remaining_ms: BIND_MS }).await
    }

    pub(super) fn is_relay_running(&self) -> bool {
        self.options.relay.as_ref().is_some_and(|relay| relay.is_running())
    }

    /// One write with the phone as its sender. The error is the reason why nothing went out. A write with an unknown end is good, because the text can
    /// be out.
    pub(super) async fn deliver(
        &self,
        binding: Binding,
        device: &PeerDevice,
        message_id: &str,
        input: Units,
    ) -> Result<(), &'static str> {
        const NO_RELAY: &str = "relay-unavailable";
        let relay = self.options.relay.as_ref().ok_or(NO_RELAY)?;
        let name = device.name.to_string_lossy();
        let sender = object([
            ("machineId", text(&(self.options.machine_id)())),
            ("sessionId", text(&phone_session_id(&device.id))),
            ("name", text(if is_connector_device(&name) { &name } else { "user" })),
            ("mode", text("unknown")),
            ("agent", text("phone")),
        ]);
        let message = object([
            ("msgId", text(message_id)),
            ("text", input.clone().into()),
            ("hopChain", Lossless::Array(Vec::new())),
        ]);
        match relay.deliver_bound_phone(binding, sender, message, input).await {
            Ok(Outcome::NotSent(reason)) => Err(reason),
            // The relay refused the request before any write.
            Err(error) if matches!(error.status, Some(400 | 401 | 404)) => Err(NO_RELAY),
            Ok(Outcome::Submitted | Outcome::Unknown) | Err(_) => Ok(()),
        }
    }

    pub(super) fn native_unavailable(&self) -> PeerReply {
        let is_linux = self.options.platform == Platform::Linux;
        refusal(409, if is_linux { NATIVE_UNAVAILABLE_LINUX } else { NATIVE_UNAVAILABLE })
    }

    // The messages.

    pub(super) async fn copy_of(&self, id: &str, is_forced: bool) -> Result<Option<Row>, HttpError> {
        let row = self.find_row(id, is_forced).await.map_err(|error| HttpError::new(500, error.message))?;
        Ok(row.map(|row| row.row().clone()))
    }

    /// `POST /api/threads/<id>/message`. `thread` keeps its percent codes.
    pub(super) async fn message(&self, exchange: &mut Exchange, thread: &str) -> Answer {
        let body = match exchange.body_of(64 * 1024).await {
            Ok(body) => body,
            Err(JsonError::Body(BodyError::TooLarge)) => return Answer::error(413, BODY_TOO_LARGE),
            Err(_) => return Answer::error(400, INVALID),
        };
        let device = device_of(exchange);
        let from = Sender { caller: Caller::of(exchange), file_owner: device.id.clone(), device, is_peer_board: false };
        match self.message_thread(decode_component(thread).as_deref(), &body, &from).await {
            Ok(reply) => reply.into(),
            Err(_) => Answer::error(500, "Cannot send the message."),
        }
    }

    /// `/peer/v1/message`
    pub(super) async fn message_member(&self, message: MemberMessage) -> Result<PeerReply, HttpError> {
        let MemberMessage { thread_id, message_id, text, files, device, file_device_id, is_from_board } = message;
        let fields = [("messageId", message_id), ("text", text), ("files", files)];
        let body = object(fields.into_iter().filter_map(|(name, value)| Some((name, value?))));
        let file_owner = file_device_id.unwrap_or_else(|| device.id.clone());
        let from = Sender { caller: Caller::Member, device, file_owner, is_peer_board: is_from_board };
        self.message_thread(Some(&thread_id), &body, &from).await
    }

    /// The checks of a message in the order of 1.26.0. An error is a 500.
    async fn message_thread(&self, id: Option<&str>, body: &Lossless, from: &Sender) -> Result<PeerReply, HttpError> {
        let find = async || if let Some(id) = id { self.copy_of(id, false).await } else { Ok(None) };
        let is_board = from.caller == Caller::Board;
        let row = if is_board { find().await? } else { None };
        // The other machine lets its boards send: no switch of this one counts.
        let is_remote_board = row.as_ref().is_some_and(|row| is_on(row, key::REMOTE));
        if !is_remote_board && !from.is_peer_board && !(self.options.message_ready)() {
            return Ok(refusal(404, SWITCH_OFF));
        }
        if !is_remote_board
            && from.caller != Caller::Member
            && let Some(denial) = self.denial(&from.device.id, Right::Message)
        {
            return Ok(refusal(403, denial));
        }
        let message = match Message::read(body) {
            Ok(message) => message,
            Err(refusal) => return Ok(refusal),
        };
        let Some(row) = (if is_board { row } else { find().await? }) else { return Ok(refusal(409, NOT_ROW)) };
        let is_remote = is_on(&row, key::REMOTE);
        if from.caller == Caller::Member && is_remote {
            return Ok(refusal(409, NOT_ROW));
        }
        if is_typed_row(&row) && message.points > 4_000 {
            return Ok(refusal(413, TOO_LONG));
        }
        if !takes_messages(&row) {
            return Ok(refusal(409, NOT_ROW));
        }
        if is_remote {
            return Ok(self.message_to_member(&row, message, from).await);
        }
        self.message_to_row(&row, message, from).await
    }

    /// `None`: a file is missing.
    async fn claim(&self, owner: &str, ids: Vec<String>) -> Result<Option<Arc<FileClaim>>, HttpError> {
        let Some(files) = self.options.phone.as_ref().and_then(|phone| phone.files()) else { return Ok(None) };
        let owner = owner.to_owned();
        let claim = blocking(move || files.claim_for_send(&owner, &ids)).await?;
        Ok(claim.map_err(|error| HttpError::new(500, error.to_string()))?.map(Arc::new))
    }

    /// Sends the message to a row of another machine, one time for each message that is in flight.
    async fn message_to_member(&self, row: &Row, message: Message, from: &Sender) -> PeerReply {
        let has_files = !message.files.is_empty();
        let (key, device_id) = ((row.text(key::ID).to_owned(), message.id.clone()), &from.device.id);
        if has_files {
            // After a confirmed send, a retry has no files to claim.
            if self.messages.borrow_mut().sent.get(&key, self.now()) == Some(&Some(device_id.clone())) {
                return sent();
            }
            if row.hidden.offline_member {
                return refusal(503, NOT_CONFIRMED);
            }
        }
        let is_allowed = (from.caller == Caller::Board || row.hidden.member_phone_message)
            && row.can_message() == Some(true)
            && (!has_files || row.flag(key::CAN_ATTACH));
        if !is_allowed || self.options.group.is_none() {
            return refusal(409, NOT_ROW);
        }
        {
            let messages = &mut *self.messages.borrow_mut();
            if messages.is_full(device_id, self.now()) {
                return refusal(429, TOO_MANY);
            }
            if !messages.member_in_flight.insert(key.clone()) {
                return refusal(409, IN_FLIGHT);
            }
        }
        let mut claim = None;
        let reply = self.forward(row, message, from, &mut claim, &key).await;
        if let Some(claim) = claim {
            claim.release();
        }
        self.messages.borrow_mut().member_in_flight.remove(&key);
        reply
    }

    async fn forward(
        &self,
        row: &Row,
        message: Message,
        from: &Sender,
        claim: &mut Option<Arc<FileClaim>>,
        key: &MessageKey,
    ) -> PeerReply {
        let device = &from.device;
        let Some(group) = &self.options.group else { return refusal(409, NOT_ROW) };
        if !message.files.is_empty() {
            *claim = match self.claim(&device.id, message.files).await {
                Ok(Some(claim)) => Some(claim),
                Ok(None) => return refusal(400, FILE_MISSING),
                Err(_) => return refusal(503, NOT_CONFIRMED),
            };
        }
        // Other messages can come into the window during the claim.
        let Some(attempt) = self.messages.borrow_mut().count(&device.id, self.now()) else {
            return refusal(429, TOO_MANY);
        };
        let message = PhoneMessage {
            message_id: message.id,
            text: message.text,
            device: device.clone(),
            files: claim.as_ref().map(|claim| claim.files.clone()).unwrap_or_default(),
            is_from_board: from.caller == Caller::Board && row.hidden.member_board_chat,
        };
        let reply = group.send_phone_message(row.clone(), message).await;
        if reply.status == 200 {
            if !(has_fields(&reply.body, &["sent"]) && is_true(reply.body.get("sent"))) {
                return refusal(503, NOT_CONFIRMED);
            }
            if let Some(claim) = claim.clone() {
                self.messages.borrow_mut().sent.put(key.clone(), self.now(), Some(device.id.clone()));
                // The files that stay go away with their time.
                let _ = blocking(move || claim.remove()).await;
            }
            return sent();
        }
        let error = text_of(reply.body.get("error")).unwrap_or_default();
        if is_member_text(reply.status, &error) {
            self.messages.borrow_mut().refund(&device.id, &attempt);
            return refusal(reply.status, &error);
        }
        if reply.status >= 500 || error == IN_FLIGHT { refusal(503, NOT_CONFIRMED) } else { refusal(409, CANNOT_SEND) }
    }

    /// Sends the message to a row of this machine. The same message goes out one time: a retry gets the kept reply.
    async fn message_to_row(&self, row: &Row, mut message: Message, from: &Sender) -> Result<PeerReply, HttpError> {
        // agy only queues a message while it asks a question. The refusal leaves no mark.
        if row.text(key::PROVIDER) == "antigravity" && row.flag(key::QUESTION_PENDING) {
            let has_no_form = is_on(row, key::QUESTION_UNAVAILABLE);
            return Ok(refusal(409, if has_no_form { AGY_NO_FORM } else { AGY_QUESTION_OPEN }));
        }
        let key = (row.text(key::ID).to_owned(), message.id.clone());
        let now_ms = self.now();
        {
            let messages = &mut *self.messages.borrow_mut();
            if messages.sent.get(&key, now_ms).is_some() {
                return Ok(sent());
            }
            if messages.in_flight.get(&key, now_ms).is_some() {
                return Ok(refusal(409, IN_FLIGHT));
            }
            messages.in_flight.put(key.clone(), now_ms, ());
        }
        let files = std::mem::take(&mut message.files);
        let mut claim = None;
        if !files.is_empty() {
            // As in 1.26.0, an error of the disk leaves the mark, so a retry in the next 10 minutes gets `IN_FLIGHT`.
            claim = self.claim(&from.file_owner, files).await?;
            if claim.is_none() {
                self.messages.borrow_mut().in_flight.0.shift_remove(&key);
                return Ok(refusal(400, FILE_MISSING));
            }
        }
        let mut attempt = None;
        let files = claim.as_ref().map(|claim| &*claim.files).unwrap_or_default();
        let result = self.send(row, &message, files, from, &mut attempt).await;
        if let Err(reply) = result {
            if let Some(claim) = claim {
                claim.release();
            }
            let messages = &mut *self.messages.borrow_mut();
            if let Some(attempt) = attempt {
                messages.refund(&from.device.id, &attempt);
            }
            messages.in_flight.0.shift_remove(&key);
            return Ok(reply);
        }
        if let Some(claim) = claim {
            blocking(move || claim.mark_used()).await?;
        }
        let messages = &mut *self.messages.borrow_mut();
        messages.in_flight.0.shift_remove(&key);
        messages.sent.put(key, self.now(), None);
        Ok(sent())
    }

    /// The error is the reply for a message that did not go out.
    async fn send(
        &self,
        row: &Row,
        message: &Message,
        files: &[ClaimedFile],
        from: &Sender,
        attempt: &mut Option<Attempt>,
    ) -> Result<(), PeerReply> {
        let device = &from.device;
        if self.messages.borrow_mut().is_full(&device.id, self.now()) {
            return Err(refusal(429, TOO_MANY));
        }
        let message_id = random_uuid();
        let (prompt, name) = (message.prompt(files), device.name.to_string_lossy());
        let input = if is_connector_device(&name) { with_connector_line(&prompt, &name) } else { prompt };
        if is_typed_row(row) && !safe_agy_text(&input.to_string_lossy()) {
            return Err(refusal(413, TOO_LONG));
        }
        let binding = self.bind(row, &message_id).await.map_err(|error| match (error.code, &error.message) {
            ("ambiguous-source", _) => refusal(409, AMBIGUOUS),
            ("wake-refused", Some(message)) => refusal(409, message),
            ("not-live", _) => refusal(409, NOT_LIVE),
            _ => refusal(409, NOT_ROW),
        })?;
        if !self.is_relay_running() {
            return Err(refusal(409, NO_RELAY));
        }
        // Other messages can come into the window during the bind.
        *attempt = self.messages.borrow_mut().count(&device.id, self.now());
        if attempt.is_none() {
            return Err(refusal(429, TOO_MANY));
        }
        if row.text(key::PROVIDER) == "antigravity" && from.caller != Caller::Member {
            // Before the write, because agy can drop the message before the relay answers.
            self.keep_for_note(&message_id, row.text(key::ID), message.preview());
        }
        let Err(reason) = self.deliver(binding, device, &message_id, input).await else { return Ok(()) };
        self.messages.borrow_mut().agy_sends.shift_remove(&message_id);
        Err(match reason {
            "native-unavailable" => self.native_unavailable(),
            "target-unavailable" | "target-changed" => refusal(409, NOT_LIVE),
            "too-large" => refusal(413, TOO_LONG),
            "relay-unavailable" => refusal(409, NO_RELAY),
            "rate-limited" => refusal(429, TOO_MANY),
            _ => refusal(409, CANNOT_SEND),
        })
    }

    // The notes.

    fn keep_for_note(&self, message_id: &str, thread_id: &str, preview: Units) {
        self.prune_notes();
        // The receipt can come 3 minutes after the mailbox drops the message.
        let expires_at_ms = self.now() + AGY_MAILBOX_TTL_MS as i64 + 180_000;
        let sends = &mut self.messages.borrow_mut().agy_sends;
        sends.insert(message_id.to_owned(), AgySend { thread_id: thread_id.to_owned(), preview, expires_at_ms });
        while sends.len() > MAX_AGY_SENDS {
            sends.shift_remove_index(0);
        }
    }

    /// Without the old notes. The lists of the server have the notes, so each change drops them.
    pub(super) fn prune_notes(&self) {
        let now_ms = self.now();
        let messages = &mut *self.messages.borrow_mut();
        messages.agy_sends.retain(|_, send| send.expires_at_ms > now_ms);
        let is_old = |note: &Lossless| match note.get("atMs") {
            Some(Lossless::Number(at_ms)) => at_ms + NOTE_TTL_MS as f64 <= now_ms as f64,
            _ => true,
        };
        if messages.notes.values().flatten().any(is_old) {
            let notes = Rc::make_mut(&mut messages.notes);
            notes.retain(|_, notes| {
                notes.retain(|note| !is_old(note));
                !notes.is_empty()
            });
            self.lists.borrow_mut().drop_texts();
        }
    }

    /// `agyDrop`: the relay says that an agent dropped a phone message.
    pub(super) fn message_dropped(&self, message_id: &str, reason: &Units) {
        self.prune_notes();
        let now_ms = self.now();
        let messages = &mut *self.messages.borrow_mut();
        let Some(send) = messages.agy_sends.shift_remove(message_id) else { return };
        let note = object([
            ("atMs", Lossless::Number(now_ms as f64)),
            ("reason", reason.clone().into()),
            ("preview", send.preview.into()),
        ]);
        let notes = Rc::make_mut(&mut messages.notes).entry(send.thread_id).or_default();
        notes.insert(0, note);
        notes.truncate(MAX_NOTES);
        self.lists.borrow_mut().drop_texts();
    }

    /// The notes for a `text=1` reply, without the old ones; `None` while there is none.
    pub(super) fn drop_notes(&self) -> Option<Rc<DropNotes>> {
        self.prune_notes();
        let notes = &self.messages.borrow().notes;
        ((self.options.send_text_ready)() && !notes.is_empty()).then(|| notes.clone())
    }
}
