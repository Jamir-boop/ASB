//! The chat of one Codex rollout (`src/codex-chat.mjs`): the newest user prompts, assistant text, and peer messages.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use regex::Regex;
use serde_json::Value;
use zstd::stream::raw::{Decoder, Operation};

use super::ChatError;
use super::page::{
    ChatItem, ChatOptions, ChatPage, ChatReply, Cursor, PageQuery, RawTurn, Role, Scope, Turn, header_line, open_file,
    peer_header, peer_turn, position_tag, read_file_page, text_lines, time_of,
};
use crate::claude::registry::is_phone_name;
use crate::data_cache::{StatSignature, path_signature};
use crate::js::{self, NoPrimitive};
use crate::limits::{CHAT_HISTORY_LIMIT, MESSAGE_TEXT_LIMIT};
use crate::message_text::cut_text;
use crate::runtime_text::SystemCall as _;

const MAX_PACKED_HISTORY_BYTES: u64 = 8 * 1024 * 1024;
/// A compressed log cannot seek, so a very large one is read whole: the frame header refuses one over this cap before any decompression, and a
/// stream that still reaches it is refused too (never old turns as the newest).
const MAX_DECOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_STREAM_LINE_BYTES: usize = 4 * 1024 * 1024;
/// The read size of `createReadStream` and the output size of the zstd stream of Node.js.
const STREAM_READ_BYTES: usize = 64 * 1024;
const STREAM_OUTPUT_BYTES: usize = 16 * 1024;
const PEER_PREFIXES: [&str; 2] = ["Peer message ", "[ASB Bridge peer message"];
const SKIPPED_USER_PREFIXES: [&str; 5] = [
    "<codex_internal_context>",
    "<send_user_message_question_reply>",
    "<environment_context>",
    "<user_instructions>",
    "<turn_aborted>",
];

/// `readCodexChat`
pub fn read_codex_chat(rollout_path: &str, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    let (file, stat) = rollout_file(rollout_path)?;
    rollout_page(&file, &stat, options)
}

/// The route answer for a local Codex row, with a conditional ETag: a `stat` of the file that the reader would read (the plain log when it exists, else
/// its `.zst`) gives the tag, an equal `If-None-Match` gives 304 with no read, and a read gives 200 with the tag.
pub fn read_codex_chat_reply(
    rollout_path: &str,
    options: &ChatOptions,
    if_none_match: &str,
) -> Result<ChatReply, ChatError> {
    let (file, stat) = rollout_file(rollout_path)?;
    let etag = options.before.is_none().then(|| Scope::snapshot(&file, &stat).etag(options.count(), options.tools));
    match etag {
        Some(etag) if etag == if_none_match => Ok(ChatReply::NotModified { etag }),
        etag => Ok(ChatReply::Page { etag, page: rollout_page(&file, &stat, options)? }),
    }
}

/// The work of the chat reader of compressed logs since the start (`getCodexChatStats`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodexChatStats {
    pub decompressions: u64,
    pub decompressed_bytes: u64,
}

static DECOMPRESSIONS: AtomicU64 = AtomicU64::new(0);
static DECOMPRESSED_BYTES: AtomicU64 = AtomicU64::new(0);

pub fn codex_chat_stats() -> CodexChatStats {
    CodexChatStats {
        decompressions: DECOMPRESSIONS.load(Ordering::Relaxed),
        decompressed_bytes: DECOMPRESSED_BYTES.load(Ordering::Relaxed),
    }
}

fn is_packed(file: &str) -> bool {
    file.to_lowercase().ends_with(".zst")
}

/// The log, or its `.zst` when the log is gone.
fn rollout_file(rollout_path: &str) -> Result<(String, StatSignature), ChatError> {
    if rollout_path.is_empty() {
        return Err(ChatError::new("No Codex rollout path."));
    }
    let error = match path_signature(rollout_path).map_err(ChatError::from) {
        Ok(stat) => return Ok((rollout_path.to_owned(), stat)),
        Err(error) => error,
    };
    if !matches!(error, ChatError::Missing(_)) || is_packed(rollout_path) {
        return Err(error);
    }
    let packed = format!("{rollout_path}.zst");
    let stat = path_signature(&packed).map_err(|_| error)?;
    Ok((packed, stat))
}

fn rollout_page(file: &str, stat: &StatSignature, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    if is_packed(file) {
        return packed_page(file, stat, options);
    }
    read_file_page(file, stat, options, |bytes, offset| {
        let mut parser = Parser::new(|position| position.to_string());
        for (start, line) in text_lines(bytes, offset) {
            parser.line(&line, start)?;
        }
        let (turns, dropped) = parser.finish();
        Ok((turns.into_iter().map(|turn| turn.item(options.tools)).collect(), dropped))
    })
}

fn packed_page(file: &str, stat: &StatSignature, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    let scope = Scope::snapshot(file, stat);
    let position = Cursor::read(options.before, &scope)?;
    let size = frame_content_size(&read_header(file)?)?;
    if position.is_some() && size > MAX_PACKED_HISTORY_BYTES {
        return Err(ChatError::InvalidCursor);
    }
    let read = packed_turns(file, &scope, size)?;
    if position.is_some() && (!read.is_pageable || Scope::snapshot(file, &path_signature(file)?) != scope) {
        return Err(ChatError::InvalidCursor);
    }
    let query = PageQuery {
        count: options.count(),
        position: position.as_ref(),
        scope: read.is_pageable.then_some(&scope),
        through: "",
    };
    let items = read.turns.iter().map(|turn| turn.clone().item(options.tools)).collect();
    query.page(items, read.dropped, true)?.ok_or(ChatError::InvalidCursor)
}

/// The two forms of a turn, so that compressed reads can share one parse.
#[derive(Clone, Debug)]
struct CodexTurn {
    plain: Turn,
    /// The version with attachments, only when the turn has some.
    with_tools: Option<Turn>,
}

impl CodexTurn {
    fn item(self, tools: bool) -> ChatItem {
        ChatItem::Turn(self.with_tools.filter(|_| tools).unwrap_or(self.plain))
    }
}

/// The two record shapes of a log.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Old,
    New,
}

/// The assistant text that is not a turn yet.
struct Assistant {
    texts: Vec<String>,
    /// An upper bound of the code points of the joined text.
    units: usize,
    at_ms: f64,
    position: u64,
}

/// The turns of one rollout, fed one line at a time, oldest first, before the limit and the size cut. It keeps only the newest finished turns: the history
/// and one more.
struct Parser {
    key_of: fn(u64) -> String,
    turns: VecDeque<CodexTurn>,
    /// The session IDs of the phone rows that wrote to this session (from their peer header): a send_message to one is a reply.
    phone_sessions: HashSet<String>,
    dropped: bool,
    assistant: Option<Assistant>,
    /// The chat record accepted just before it, with its shape, for the cross-shape duplicate drop.
    last: Option<(Shape, Role, String)>,
    position: u64,
}

impl Parser {
    fn new(key_of: fn(u64) -> String) -> Self {
        Self {
            key_of,
            turns: VecDeque::new(),
            phone_sessions: HashSet::new(),
            dropped: false,
            assistant: None,
            last: None,
            position: 0,
        }
    }

    fn push(&mut self, turn: &RawTurn, position: u64) {
        let key = (self.key_of)(position);
        let (plain, has_files) = turn.shape(false, key.clone());
        let with_tools = has_files.then(|| turn.shape(true, key).0);
        self.turns.push_back(CodexTurn { plain, with_tools });
        if self.turns.len() > CHAT_HISTORY_LIMIT + 1 {
            self.turns.pop_front();
            self.dropped = true;
        }
    }

    fn flush(&mut self) {
        if let Some(assistant) = self.assistant.take() {
            self.push(&RawTurn::assistant(assistant.texts.join("\n\n"), assistant.at_ms), assistant.position);
        }
    }

    /// A thread started on an older CLI and resumed on 0.173 has both shapes: drop only the same turn of the other shape.
    fn keep(&mut self, shape: Shape, role: Role, text: &str) -> bool {
        if self.last.as_ref().is_some_and(|last| last.0 != shape && last.1 == role && last.2 == text) {
            return false;
        }
        self.last = Some((shape, role, text.to_owned()));
        true
    }

    fn add_user(&mut self, shape: Shape, message: &str, at_ms: f64) {
        if let Some((name, session_id)) = peer_header(header_line(message).0)
            && name.is_some_and(is_phone_name)
        {
            self.phone_sessions.insert(session_id.to_owned());
        }
        // An image-only prompt gives an empty text: no turn, as the Claude reader has none for a user record without text.
        if js::trim(message).is_empty() {
            return;
        }
        let turn = if has_peer_prefix(message) {
            peer_turn(message, at_ms)
        } else if SKIPPED_USER_PREFIXES.iter().any(|prefix| message.starts_with(prefix)) {
            return;
        } else {
            None
        };
        let turn = turn.unwrap_or_else(|| RawTurn::user(message, at_ms));
        if self.keep(shape, turn.role, &turn.text) {
            self.flush();
            self.push(&turn, self.position);
        }
    }

    /// A reply to a phone row is its own assistant turn (as each SendMessage to a phone is in the Claude reader), not joined with the assistant text
    /// around it.
    fn add_phone_reply(&mut self, message: &str, at_ms: f64) {
        if !message.is_empty() && self.keep(Shape::New, Role::Assistant, message) {
            self.flush();
            self.push(&RawTurn::assistant(message, at_ms), self.position);
        }
    }

    fn add_assistant(&mut self, shape: Shape, message: &str, at_ms: f64) {
        if message.is_empty() || !self.keep(shape, Role::Assistant, message) {
            return;
        }
        let position = self.position;
        let assistant =
            self.assistant.get_or_insert_with(|| Assistant { texts: Vec::new(), units: 0, at_ms, position });
        assistant.texts.push(message.to_owned());
        assistant.units += js::utf16_len(message);
        // More than 2 units per code point: past this the kept text is only the first points, so join and cut once here.
        if assistant.units > 2 * MESSAGE_TEXT_LIMIT {
            assistant.texts = vec![cut_text(&assistant.texts.join("\n\n")).into_owned()];
            assistant.units = MESSAGE_TEXT_LIMIT;
        }
    }

    /// One rollout line. A line without one of these record types is not parsed: tool output and other lines never reach the JSON parser.
    fn line(&mut self, text: &str, position: u64) -> Result<(), NoPrimitive> {
        static RECORD_MARKER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#""(?:user_message|agent_message|item_completed)""#).expect("a constant pattern")
        });
        self.position = position;
        if !RECORD_MARKER.is_match(text) {
            return Ok(());
        }
        let Ok(record) = js::parse(text) else { return Ok(()) };
        if record["type"] != "event_msg" {
            return Ok(());
        }
        let payload = &record["payload"];
        let at_ms = || time_of(record.get("timestamp"));
        match (payload["type"].as_str(), payload["message"].as_str()) {
            (Some("user_message"), Some(message)) => self.add_user(Shape::Old, message, at_ms()?),
            (Some("agent_message"), Some(message)) => self.add_assistant(Shape::Old, message, at_ms()?),
            (Some("item_completed"), _) => self.item(&payload["item"], at_ms)?,
            _ => {}
        }
        Ok(())
    }

    fn item(&mut self, item: &Value, at_ms: impl Fn() -> Result<f64, NoPrimitive>) -> Result<(), NoPrimitive> {
        let is_bridge = |field: &str| item[field] == "asb_bridge";
        match item["type"].as_str() {
            Some("UserMessage") => self.add_user(Shape::New, &content_text(&item["content"], &["text"]), at_ms()?),
            // phase (`commentary`/`final_answer`) does not matter: any AgentMessage text is assistant text.
            Some("AgentMessage") => {
                self.add_assistant(Shape::New, &content_text(&item["content"], &["Text", "text"]), at_ms()?);
            }
            // Codex 0.173 logs a Bridge delivery as the output of the Bridge's own `peer_message` tool: a peer turn when it has the header.
            Some("FunctionCallOutput") if is_bridge("namespace") && item["name"] == "peer_message" => {
                if let Some(output) = item["output"].as_str().filter(|output| has_peer_prefix(output)) {
                    self.add_user(Shape::New, output, at_ms()?);
                }
            }
            // A Bridge send_message to the phone row of this session is an assistant turn with its text (the phone is no real peer).
            Some("McpToolCall") if is_bridge("server") && item["tool"] == "send_message" => {
                let arguments = &item["arguments"];
                let is_reply = arguments["sessionId"].as_str().is_some_and(|id| self.phone_sessions.contains(id));
                if let Some(text) = arguments["text"].as_str().filter(|_| is_reply) {
                    self.add_phone_reply(text, at_ms()?);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(mut self) -> (VecDeque<CodexTurn>, bool) {
        self.flush();
        (self.turns, self.dropped)
    }
}

fn has_peer_prefix(message: &str) -> bool {
    PEER_PREFIXES.iter().any(|prefix| message.starts_with(prefix))
}

/// The text of the `content` parts with an exact `type` (`text` for a user prompt; `Text` or `text` for assistant text).
fn content_text(content: &Value, types: &[&str]) -> String {
    let parts = content.as_array().into_iter().flatten();
    let texts = parts.filter(|part| part["type"].as_str().is_some_and(|kind| types.contains(&kind)));
    texts.filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n")
}

fn frame_error(reason: &str) -> ChatError {
    ChatError::coded("ZSTD_FRAME", format!("The Codex chat of this rollout cannot be read. {reason}"))
}

/// The header bytes of a compressed log: the magic (4), the frame header descriptor (1), the window descriptor when the single-segment flag is off (1),
/// the dictionary ID (0 to 4), and the content size (1, 2, 4, or 8).
fn read_header(file: &str) -> Result<Vec<u8>, ChatError> {
    let mut header = Vec::new();
    open_file(file)?.take(18).read_to_end(&mut header).with_call("read")?;
    Ok(header)
}

/// The content size of the first zstd frame, from its header bytes only.
/// shortcut: only the first frame is read, so later frames are not counted; upgrade if Codex writes a multi-frame log.
fn frame_content_size(header: &[u8]) -> Result<u64, ChatError> {
    let [0x28, 0xb5, 0x2f, 0xfd, descriptor, ..] = *header else { return Err(frame_error("No zstd frame.")) };
    let single_segment = (descriptor >> 5) & 1 == 1;
    // Bit 3 is unused and must be zero; a dictID flag of 3 is reserved.
    if descriptor & 0x08 != 0 || descriptor & 0x03 == 3 {
        return Err(frame_error("Unsupported frame header."));
    }
    let dictionary_bytes = [0, 1, 2, 4][usize::from(descriptor & 0x03)];
    let size_bytes = [usize::from(single_segment), 2, 4, 8][usize::from(descriptor >> 6)];
    let at = 5 + usize::from(!single_segment) + dictionary_bytes;
    if size_bytes == 0 {
        return Err(frame_error("No content size in the frame header."));
    }
    let bytes = header.get(at..at + size_bytes).ok_or_else(|| frame_error("The frame header is cut."))?;
    let size = bytes.iter().rev().fold(0, |size, byte| size << 8 | u64::from(*byte));
    let size = if size_bytes == 2 { size + 256 } else { size };
    if size > 9_007_199_254_740_991 { Err(frame_error("The content size is invalid.")) } else { Ok(size) }
}

/// The turns of a compressed log.
#[derive(Debug)]
struct PackedTurns {
    turns: VecDeque<CodexTurn>,
    dropped: bool,
    is_pageable: bool,
}

type SharedRead = Arc<OnceLock<Result<Arc<PackedTurns>, ChatError>>>;

/// Simultaneous reads of one compressed snapshot share its parse. Nothing is kept after it.
fn packed_turns(file: &str, scope: &Scope, frame_size: u64) -> Result<Arc<PackedTurns>, ChatError> {
    static READS: LazyLock<Mutex<HashMap<Scope, SharedRead>>> = LazyLock::new(Mutex::default);
    let reads = || READS.lock().unwrap_or_else(PoisonError::into_inner);
    let shared = reads().entry(scope.clone()).or_default().clone();
    let read = shared.get_or_init(|| {
        let read = read_packed_turns(file, frame_size).map(Arc::new);
        reads().remove(scope);
        read
    });
    read.clone()
}

/// The lines of a decompressed stream. A line longer than `MAX_STREAM_LINE_BYTES` is skipped (a huge tool output).
/// shortcut: upgrade if a chat line can be that long.
struct StreamLines {
    parser: Parser,
    line: Vec<u8>,
    is_skipping: bool,
    number: u64,
}

impl StreamLines {
    fn take(&mut self, piece: &[u8]) {
        if self.line.len() + piece.len() > MAX_STREAM_LINE_BYTES {
            self.is_skipping = true;
            self.line = Vec::new();
        }
        if !self.is_skipping {
            self.line.extend_from_slice(piece);
        }
    }

    fn end_line(&mut self) -> Result<(), NoPrimitive> {
        if !self.is_skipping {
            self.parser.line(&String::from_utf8_lossy(&self.line), self.number)?;
        }
        self.number += 1;
        self.is_skipping = false;
        self.line.clear();
        Ok(())
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), NoPrimitive> {
        let mut pieces = bytes.split(|byte| *byte == b'\n');
        self.take(pieces.next().unwrap_or_default());
        for piece in pieces {
            self.end_line()?;
            self.take(piece);
        }
        Ok(())
    }
}

/// The turns of a compressed log (`<rolloutPath>.zst`, while the plain log is gone), one line at a time. It fails when the stream fails, when the frame
/// header gives a size over `MAX_DECOMPRESSED_BYTES` (before any decompression), and when the stream still reaches that cap.
/// shortcut: the frame header count covers only the first frame; a plain stream over the cap throws instead of showing old turns.
fn read_packed_turns(file: &str, frame_size: u64) -> Result<PackedTurns, ChatError> {
    // Refuse a huge log from its header alone: a decompression of it would take long and could show old turns as newest.
    if frame_size > MAX_DECOMPRESSED_BYTES {
        return Err(frame_error("The log is too large."));
    }
    DECOMPRESSIONS.fetch_add(1, Ordering::Relaxed);
    let key_of = |position| position_tag(&js::number(position as f64));
    let mut lines = StreamLines { parser: Parser::new(key_of), line: Vec::new(), is_skipping: false, number: 0 };
    let mut decompressed = 0;
    let read = decompress(file, |piece| {
        if decompressed + piece.len() as u64 > MAX_DECOMPRESSED_BYTES {
            return Err(ChatError::new("The Codex chat read reached its decompressed byte cap."));
        }
        decompressed += piece.len() as u64;
        Ok(lines.push(piece)?)
    });
    DECOMPRESSED_BYTES.fetch_add(decompressed, Ordering::Relaxed);
    read?;
    lines.end_line()?;
    let (turns, dropped) = lines.parser.finish();
    Ok(PackedTurns { turns, dropped, is_pageable: decompressed <= MAX_PACKED_HISTORY_BYTES })
}

/// The zstd stream of Node.js, with the rules that `read_compressed` of `codex::rollout` explains: it ends when a frame ends inside a read block, with room
/// in the output. The rest of this block is ignored, and an error or more output in a later block makes the log unreadable.
fn decompress(file: &str, mut push: impl FnMut(&[u8]) -> Result<(), ChatError>) -> Result<(), ChatError> {
    let unreadable = |error: std::io::Error| ChatError::new(error.to_string());
    let mut input = open_file(file)?;
    let mut decoder = Decoder::new().map_err(unreadable)?;
    let mut block = vec![0; STREAM_READ_BYTES];
    let mut output = vec![0; STREAM_OUTPUT_BYTES];
    let mut output_length = 0;
    // The bytes that the open frame still needs; 0 is the end of a frame.
    let mut missing = 1;
    let mut has_ended = false;
    // The decoder calls for the block with the end of the frame.
    let mut steps = 0;
    loop {
        let block_length = input.read(&mut block).with_call("read")?;
        if block_length == 0 {
            break;
        }
        let mut rest = &block[..block_length];
        if has_ended {
            let closes_early = steps > 2 && block_length < STREAM_READ_BYTES;
            if closes_early || decoder.run_on_buffers(rest, &mut output).map_err(unreadable)?.bytes_written > 0 {
                return Err(ChatError::coded("ERR_STREAM_PREMATURE_CLOSE", "Premature close"));
            }
            steps = 0;
            continue;
        }
        steps = 0;
        loop {
            steps += 1;
            let step = decoder.run_on_buffers(rest, &mut output[output_length..]).map_err(unreadable)?;
            push(&output[output_length..output_length + step.bytes_written])?;
            output_length += step.bytes_written;
            rest = &rest[step.bytes_read..];
            missing = step.remaining;
            if output_length < output.len() {
                has_ended = !rest.is_empty();
                break;
            }
            output_length = 0;
            // The frame ended with the full output, and there is no input for the next one.
            if missing == 0 && rest.is_empty() {
                break;
            }
        }
    }
    if missing != 0 && !has_ended {
        return Err(ChatError::coded("Z_BUF_ERROR", "unexpected end of file"));
    }
    Ok(())
}
