//! The HTTP/1 parser of Node.js 24 (llhttp 9.4 in its strict mode, and the limits of `node_http_parser.cc`): the same messages, and the
//! same error at the same byte. `tests/fixtures/http.json` compares it with the parser of Node.js.

use std::ops::Range;

/// The largest chunk extensions of one chunk.
const MAX_CHUNK_EXTENSIONS: usize = 16 * 1024;

/// `kMaxHeaderFieldsCount`: at the name of this header, Node.js gives those before it to its JavaScript code.
const MAX_WAITING_FIELDS: usize = 32;

/// The methods for `HTTP/`: `http.METHODS` of Node.js 24.
const METHODS: [&str; 35] = [
    "ACL",
    "BIND",
    "CHECKOUT",
    "CONNECT",
    "COPY",
    "DELETE",
    "GET",
    "HEAD",
    "LINK",
    "LOCK",
    "M-SEARCH",
    "MERGE",
    "MKACTIVITY",
    "MKCALENDAR",
    "MKCOL",
    "MOVE",
    "NOTIFY",
    "OPTIONS",
    "PATCH",
    "POST",
    "PROPFIND",
    "PROPPATCH",
    "PURGE",
    "PUT",
    "QUERY",
    "REBIND",
    "REPORT",
    "SEARCH",
    "SOURCE",
    "SUBSCRIBE",
    "TRACE",
    "UNBIND",
    "UNLINK",
    "UNLOCK",
    "UNSUBSCRIBE",
];

/// The other methods that the parser of Node.js knows: those of `RTSP/`, and the start of HTTP/2.
const OTHER_METHODS: [&str; 12] = [
    "ANNOUNCE",
    "DESCRIBE",
    "FLUSH",
    "GET_PARAMETER",
    "PAUSE",
    "PLAY",
    "PRI",
    "RECORD",
    "REDIRECT",
    "SETUP",
    "SET_PARAMETER",
    "TEARDOWN",
];

/// What follows the first line of `PRI * HTTP/2.0`.
const PREFACE: &[u8] = b"\r\n\r\nSM\r\n\r\n";

/// `error.code` and `error.reason` of Node.js.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ParseError {
    pub code: &'static str,
    pub reason: &'static str,
}

const fn fault(code: &'static str, reason: &'static str) -> ParseError {
    ParseError { code, reason }
}

const fn bad_target(reason: &'static str) -> ParseError {
    fault("HPE_INVALID_URL", reason)
}

const BAD_TARGET_SPACE: ParseError = bad_target("Invalid characters in url");

/// The rules with no other name in llhttp.
const fn strict(reason: &'static str) -> ParseError {
    fault("HPE_STRICT", reason)
}

const fn no_carriage_return(reason: &'static str) -> ParseError {
    fault("HPE_CR_EXPECTED", reason)
}

const HEAD_OVERFLOW: ParseError = fault("HPE_HEADER_OVERFLOW", "Header overflow");
const EXTENSIONS_OVERFLOW: ParseError = fault("HPE_CHUNK_EXTENSIONS_OVERFLOW", "Chunk extensions overflow");
const BAD_CODING: ParseError = fault("HPE_INVALID_TRANSFER_ENCODING", "Invalid `Transfer-Encoding` header value");
const BAD_TOKEN: ParseError = fault("HPE_INVALID_HEADER_TOKEN", "Invalid header token");
const BAD_FIELD: ParseError = fault("HPE_INVALID_HEADER_TOKEN", "Invalid header field char");
const BAD_VALUE: ParseError = fault("HPE_INVALID_HEADER_TOKEN", "Invalid header value char");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Request,
    Reply,
}

/// The start of a message. The names of the headers are in lower case, and a value has no space at its ends.
#[derive(Debug, Default)]
pub(super) struct Head {
    /// Empty for a reply.
    pub method: String,
    pub target: Vec<u8>,
    /// 0 for a request.
    pub status: u16,
    pub version: (u8, u8),
    pub headers: Vec<(String, Vec<u8>)>,
    /// `shouldKeepAlive`
    pub keep_alive: bool,
    /// `Connection: upgrade` with an `Upgrade` header.
    pub upgrade: bool,
}

#[derive(Debug)]
pub(super) enum Event {
    /// The first byte of a message.
    Begin,
    Head(Head),
    /// A part of the body: its place in the input.
    Body(Range<usize>),
    /// Node.js gives headers to its JavaScript code before the head is complete, or the trailers of a message (`Flush`). What waits there
    /// runs then, as after a part of a body. After the first time, it also does so at the end of each head of the connection.
    Turn,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Start,
    Method,
    SpacesBeforeTarget,
    Target(Target),
    Protocol,
    Major,
    Dot,
    Minor,
    RequestLineEnd,
    RequestLineLf,
    /// The place in `PREFACE`.
    Preface(usize),
    SpaceBeforeStatus,
    /// The count of its digits.
    Status(u8),
    AfterStatus,
    Reason,
    ReplyLineLf,
    /// The first header, where a space has its own error.
    FirstField,
    FieldStart,
    Field,
    ValueStart,
    ValueStartLf,
    AfterEmptyValue,
    Value(Value),
    ValueLf,
    AfterValue,
    HeadersLf,
    HeadersRead,
    /// After `Event::Head`.
    HeadersDone,
    ChunkSizeStart,
    ChunkSize,
    ChunkSizeLf,
    ExtensionStart,
    ExtensionName,
    ExtensionValue,
    ExtensionQuoted,
    ExtensionEscaped,
    ExtensionAfterQuoted,
    ChunkData,
    ChunkDataCr,
    ChunkDataLf,
    Sized,
    UntilEnd,
    Done,
    /// After the last message of a connection.
    Closed,
    Failed(ParseError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Start,
    Scheme,
    SchemeSlash,
    SchemeSlashes,
    Server,
    /// Directly after the `@`.
    ServerAt,
    Path,
    Query,
    Fragment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    General,
    Length,
    LengthSpaces,
    /// The place in `chunked`.
    Coding(usize),
    CodingToken,
    CodingSpaces,
}

const CHUNKED: &[u8] = b"chunked";

#[derive(Debug, Default)]
struct Flags {
    keep_alive: bool,
    close: bool,
    upgrade_word: bool,
    upgrade_header: bool,
    length: bool,
    coding: bool,
    chunked: bool,
    trailing: bool,
}

pub(super) struct Parser {
    kind: Kind,
    max_head: usize,
    max_headers: usize,
    state: State,
    /// The word that comes now: a method, a target, a header name or value.
    word: Vec<u8>,
    field: Vec<u8>,
    head: Head,
    flags: Flags,
    /// The bytes that are left of the body or of the chunk.
    left: u64,
    /// `header_nread_`, and the bytes that are not in it yet: Node.js counts a part when it ends or when the input ends.
    head_size: usize,
    extensions_size: usize,
    uncounted: usize,
    /// The complete headers of this head, or the trailers.
    field_count: usize,
    /// The next event is a `Turn`.
    has_turn: bool,
    /// `have_flushed_`
    has_flushed: bool,
    /// The connection cannot end here.
    in_message: bool,
    /// The message, or the one before this head, asks for another protocol. Node.js then gives no error, and only stops to read.
    is_muted: bool,
    /// The caller sets it after `Event::Head`: the message has no body, as the reply to `HEAD`.
    pub no_body: bool,
}

fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

/// A byte of a header value.
fn is_text(byte: u8) -> bool {
    byte == b'\t' || (byte >= b' ' && byte != 0x7f)
}

fn is_server_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-_.!~*'()%;:&=+$,[]".contains(&byte)
}

fn known_methods() -> impl Iterator<Item = &'static [u8]> {
    METHODS.iter().chain(&OTHER_METHODS).map(|method| method.as_bytes())
}

impl Parser {
    /// A request with more than `max_headers` headers is refused; a reply loses those after them. `max_head` is for the target, the reason, and the headers.
    pub fn new(kind: Kind, max_head: usize, max_headers: usize) -> Self {
        Self {
            kind,
            max_head,
            max_headers,
            state: State::Start,
            word: Vec::new(),
            field: Vec::new(),
            head: Head::default(),
            flags: Flags::default(),
            left: 0,
            head_size: 0,
            extensions_size: 0,
            uncounted: 0,
            field_count: 0,
            has_turn: false,
            has_flushed: false,
            in_message: false,
            is_muted: false,
            no_body: false,
        }
    }

    /// The next event in `input` from the place `at`, or `None` when all of it is read. After an error, each call gives the error again.
    pub fn next(&mut self, input: &[u8], at: &mut usize) -> Result<Option<Event>, ParseError> {
        let result = self.step(input, at).inspect_err(|error| self.state = State::Failed(*error));
        if result.is_err() && self.is_muted {
            *at = input.len();
            return Ok(None);
        }
        result
    }

    /// The connection ended. A body with no length is then complete.
    pub fn finish(&mut self) -> Result<Option<Event>, ParseError> {
        match self.state {
            State::Failed(_) => Ok(None),
            State::UntilEnd => {
                self.state = State::Done;
                self.next(&[], &mut 0)
            }
            _ if self.in_message && !self.is_muted => Err(fault("HPE_INVALID_EOF_STATE", "Invalid EOF state")),
            _ => Ok(None),
        }
    }

    fn step(&mut self, input: &[u8], at: &mut usize) -> Result<Option<Event>, ParseError> {
        loop {
            match self.state {
                State::HeadersRead => {
                    self.state = State::HeadersDone;
                    return Ok(Some(Event::Head(self.take_head())));
                }
                State::HeadersDone => self.after_headers()?,
                State::Done => return Ok(Some(self.end_message(input, at))),
                State::Failed(error) => return Err(error),
                _ => {}
            }
            let Some(&byte) = input.get(*at) else {
                // `after_headers` can have ended the message.
                if self.state == State::Done {
                    continue;
                }
                self.count()?;
                return Ok(None);
            };
            match self.state {
                State::Done => continue,
                State::Start if !matches!(byte, b'\r' | b'\n') => {
                    self.begin();
                    return Ok(Some(Event::Begin));
                }
                State::Closed if !matches!(byte, b'\r' | b'\n') => {
                    return Err(fault("HPE_CLOSED_CONNECTION", "Data after `Connection: close`"));
                }
                State::Start | State::Closed => *at += 1,
                State::Sized | State::ChunkData | State::UntilEnd => {
                    let rest = input.len() - *at;
                    let size = usize::try_from(self.left).map_or(rest, |left| left.min(rest));
                    self.left -= size as u64;
                    self.state = match self.state {
                        State::Sized if self.left == 0 => State::Done,
                        State::ChunkData if self.left == 0 => State::ChunkDataCr,
                        State::UntilEnd => {
                            self.left = u64::MAX;
                            State::UntilEnd
                        }
                        state => state,
                    };
                    *at += size;
                    return Ok(Some(Event::Body(*at - size..*at)));
                }
                _ => {
                    let result = self.byte(byte);
                    if std::mem::take(&mut self.has_turn) {
                        self.has_flushed = true;
                        match result {
                            Ok(()) => *at += 1,
                            Err(error) => self.state = State::Failed(error),
                        }
                        return Ok(Some(Event::Turn));
                    }
                    result?;
                    *at += 1;
                }
            }
        }
    }

    fn begin(&mut self) {
        self.state = if self.kind == Kind::Request { State::Method } else { State::Protocol };
        self.head = Head::default();
        self.flags = Flags::default();
        self.word.clear();
        self.left = 0;
        (self.extensions_size, self.field_count) = (0, 0);
        self.in_message = true;
        self.no_body = false;
    }

    fn take_head(&mut self) -> Head {
        (self.head_size, self.field_count, self.is_muted) = (0, 0, self.asks_for_upgrade());
        self.head.keep_alive = self.keeps_connection();
        self.head.upgrade = self.flags.upgrade_word && self.flags.upgrade_header;
        let headers = std::mem::take(&mut self.head.headers);
        Head { method: self.head.method.clone(), target: std::mem::take(&mut self.head.target), headers, ..self.head }
    }

    /// `llhttp_should_keep_alive`
    fn keeps_connection(&self) -> bool {
        let wanted = if self.head.version == (1, 1) { !self.flags.close } else { self.flags.keep_alive };
        wanted && !self.ends_with_connection()
    }

    /// `llhttp_message_needs_eof`
    fn ends_with_connection(&self) -> bool {
        if self.kind == Kind::Request || self.no_body || matches!(self.head.status, 100..=199 | 204 | 304) {
            return false;
        }
        !self.flags.chunked && (self.flags.coding || !self.flags.length)
    }

    fn asks_for_upgrade(&self) -> bool {
        match self.kind {
            Kind::Request => self.head.method == "CONNECT" || (self.flags.upgrade_word && self.flags.upgrade_header),
            Kind::Reply => self.head.status == 101,
        }
    }

    /// `llhttp__after_headers_complete`
    fn after_headers(&mut self) -> Result<(), ParseError> {
        let has_body = self.flags.chunked || self.left > 0;
        let is_other_protocol = self.asks_for_upgrade() && (self.head.method == "CONNECT" || self.no_body || !has_body);
        let has_no_body = self.no_body || matches!(self.head.status, 100..=103 | 204 | 304);
        self.state = if is_other_protocol || has_no_body {
            State::Done
        } else if self.flags.chunked {
            State::ChunkSizeStart
        } else if self.flags.coding && self.kind == Kind::Request {
            return Err(fault("HPE_INVALID_TRANSFER_ENCODING", "Request has invalid `Transfer-Encoding`"));
        } else if self.flags.coding || self.ends_with_connection() {
            self.left = u64::MAX;
            State::UntilEnd
        } else if self.left == 0 {
            State::Done
        } else {
            State::Sized
        };
        Ok(())
    }

    fn end_message(&mut self, input: &[u8], at: &mut usize) -> Event {
        self.in_message = false;
        self.state = if self.keeps_connection() { State::Start } else { State::Closed };
        // The bytes that follow belong to another protocol, and Node.js drops the rest of its packet.
        if self.is_muted {
            *at = input.len();
        }
        Event::End
    }

    fn keep(&mut self, byte: u8) {
        self.word.push(byte);
        self.uncounted += 1;
    }

    /// `TrackHeader` and `on_chunk_extension`
    fn count(&mut self) -> Result<(), ParseError> {
        let size = std::mem::take(&mut self.uncounted);
        if matches!(
            self.state,
            State::ExtensionName
                | State::ExtensionValue
                | State::ExtensionQuoted
                | State::ExtensionEscaped
                | State::ExtensionAfterQuoted
        ) {
            self.extensions_size += size;
            return if self.extensions_size > MAX_CHUNK_EXTENSIONS { Err(EXTENSIONS_OVERFLOW) } else { Ok(()) };
        }
        self.head_size += size;
        let is_one_more =
            self.kind == Kind::Request && self.state == State::Field && self.field_count >= self.max_headers;
        if is_one_more || (size > 0 && self.head_size >= self.max_head) { Err(HEAD_OVERFLOW) } else { Ok(()) }
    }

    /// An error in a part that counts first.
    fn refuse(&mut self, error: ParseError) -> Result<(), ParseError> {
        self.count().and(Err(error))
    }

    fn byte(&mut self, byte: u8) -> Result<(), ParseError> {
        self.state = match self.state {
            State::Method => return self.method(byte),
            State::SpacesBeforeTarget if byte == b' ' => State::SpacesBeforeTarget,
            State::SpacesBeforeTarget => return self.target(Target::Start, byte),
            State::Target(part) => return self.target(part, byte),
            State::Protocol => return self.protocol(byte),
            State::Major if byte.is_ascii_digit() => {
                self.head.version.0 = byte - b'0';
                State::Dot
            }
            State::Major => return Err(fault("HPE_INVALID_VERSION", "Invalid major version")),
            State::Dot if byte == b'.' => State::Minor,
            State::Dot => return Err(fault("HPE_INVALID_VERSION", "Expected dot")),
            State::Minor => return self.minor(byte),
            State::Preface(place) if byte == PREFACE[place] => {
                if place + 1 == PREFACE.len() {
                    return Err(fault("HPE_PAUSED_H2_UPGRADE", "Pause on PRI/Upgrade"));
                }
                State::Preface(place + 1)
            }
            State::Preface(_) => return Err(fault("HPE_INVALID_VERSION", "Expected HTTP/2 Connection Preface")),
            State::RequestLineEnd if byte == b'\r' => State::RequestLineLf,
            State::RequestLineEnd => return Err(fault("HPE_INVALID_VERSION", "Expected CRLF after version")),
            State::RequestLineLf | State::ReplyLineLf if byte == b'\n' => State::FirstField,
            State::RequestLineLf if self.head.version == (0, 9) => return Err(bad_target("Expected CRLF")),
            State::RequestLineLf => return Err(strict("Expected CRLF after version")),
            State::ReplyLineLf => return Err(strict("Expected LF after CR")),
            State::SpaceBeforeStatus if byte == b' ' => State::Status(0),
            State::SpaceBeforeStatus => return Err(fault("HPE_INVALID_VERSION", "Expected space after version")),
            State::Status(count) if byte.is_ascii_digit() => {
                self.head.status = self.head.status * 10 + u16::from(byte - b'0');
                if count == 2 { State::AfterStatus } else { State::Status(count + 1) }
            }
            State::Status(_) => return Err(fault("HPE_INVALID_STATUS", "Invalid status code")),
            State::AfterStatus if byte == b' ' => State::Reason,
            State::AfterStatus if byte == b'\r' => State::ReplyLineLf,
            State::AfterStatus => return Err(fault("HPE_INVALID_STATUS", "Invalid response status")),
            State::Reason if matches!(byte, b'\r' | b'\n') => {
                if byte == b'\n' {
                    return self.refuse(no_carriage_return("Missing expected CR after response line"));
                }
                self.count()?;
                State::ReplyLineLf
            }
            State::Reason => {
                self.uncounted += 1;
                State::Reason
            }
            State::ChunkSizeStart
            | State::ChunkSize
            | State::ChunkSizeLf
            | State::ExtensionStart
            | State::ExtensionName
            | State::ExtensionValue
            | State::ExtensionQuoted
            | State::ExtensionEscaped
            | State::ExtensionAfterQuoted
            | State::ChunkDataCr
            | State::ChunkDataLf => return self.chunk(byte),
            _ => return self.header(byte),
        };
        Ok(())
    }

    fn method(&mut self, byte: u8) -> Result<(), ParseError> {
        let is_complete = known_methods().any(|method| method == self.word);
        if byte == b' ' && is_complete {
            self.head.method = std::mem::take(&mut self.word).into_iter().map(char::from).collect();
            self.state = State::SpacesBeforeTarget;
            return Ok(());
        }
        self.word.push(byte);
        if known_methods().any(|method| method.starts_with(&self.word)) {
            return Ok(());
        }
        let reason = if is_complete { "Expected space after method" } else { "Invalid method encountered" };
        Err(fault("HPE_INVALID_METHOD", reason))
    }

    fn target(&mut self, part: Target, byte: u8) -> Result<(), ParseError> {
        // `CONNECT` has only the server.
        let part = if part == Target::Start && self.head.method == "CONNECT" { Target::Server } else { part };
        let is_early = matches!(part, Target::Start | Target::Scheme | Target::SchemeSlash | Target::SchemeSlashes);
        match byte {
            b' ' | b'\r' | b'\n' if !is_early => {
                self.count()?;
                self.head.target = std::mem::take(&mut self.word);
                self.state = match byte {
                    b' ' => State::Protocol,
                    _ => {
                        self.head.version = (0, 9);
                        if byte == b'\r' { State::RequestLineLf } else { State::FirstField }
                    }
                };
                return Ok(());
            }
            b' ' | b'\r' | b'\n' | b'\t' | 0x0c if part != Target::SchemeSlashes => {
                return Err(BAD_TARGET_SPACE);
            }
            _ => {}
        }
        let next = match (part, byte) {
            (Target::Start, b'/' | b'*') => Target::Path,
            (Target::Start | Target::Scheme, _) if byte.is_ascii_alphabetic() => Target::Scheme,
            (Target::Start, _) => return Err(bad_target("Unexpected start char in url")),
            (Target::Scheme, b':') => Target::SchemeSlash,
            (Target::SchemeSlash, b'/') => Target::SchemeSlashes,
            (Target::SchemeSlashes, b'/') => Target::Server,
            (Target::Scheme | Target::SchemeSlash | Target::SchemeSlashes, _) => {
                return Err(bad_target("Unexpected char in url schema"));
            }
            (Target::Server | Target::ServerAt, b'/') => Target::Path,
            (Target::Server | Target::ServerAt | Target::Path, b'?') => Target::Query,
            (Target::Server, b'@') => Target::ServerAt,
            (Target::ServerAt, b'@') => return Err(bad_target("Double @ in url")),
            (Target::Server | Target::ServerAt, _) if is_server_byte(byte) => Target::Server,
            (Target::Server | Target::ServerAt, _) => return Err(bad_target("Unexpected char in url server")),
            (Target::Path | Target::Query, b'#') => Target::Fragment,
            _ if byte.is_ascii_graphic() => part,
            (Target::Path, _) => return Err(bad_target("Invalid char in url path")),
            (Target::Query, _) => return Err(bad_target("Invalid char in url query")),
            (Target::Fragment, _) => return Err(bad_target("Invalid char in url fragment start")),
        };
        self.keep(byte);
        self.state = State::Target(next);
        Ok(())
    }

    fn protocol(&mut self, byte: u8) -> Result<(), ParseError> {
        const NAMES: [&[u8]; 3] = [b"HTTP/", b"RTSP/", b"ICE/"];
        if self.word.is_empty() && self.kind == Kind::Request {
            match byte {
                b' ' => return Ok(()),
                b'\t' | 0x0c => return Err(BAD_TARGET_SPACE),
                _ => {}
            }
        }
        self.word.push(byte);
        if !NAMES.iter().any(|name| name.starts_with(&self.word)) {
            return Err(fault("HPE_INVALID_CONSTANT", "Expected HTTP/, RTSP/ or ICE/"));
        }
        if byte != b'/' {
            return Ok(());
        }
        let method = &*self.head.method;
        let is_other = OTHER_METHODS.contains(&method) && method != "PRI";
        let (fits, reason) = match self.word[0] {
            b'H' => (!is_other, "Invalid method for HTTP/x.x request"),
            b'R' => (is_other || matches!(method, "GET" | "POST" | "OPTIONS"), "Invalid method for RTSP/x.x request"),
            _ => (method == "SOURCE", "Expected SOURCE method for ICE/x.x request"),
        };
        if self.kind == Kind::Request && !fits {
            return Err(fault("HPE_INVALID_CONSTANT", reason));
        }
        self.word.clear();
        self.state = State::Major;
        Ok(())
    }

    fn minor(&mut self, byte: u8) -> Result<(), ParseError> {
        if !byte.is_ascii_digit() {
            return Err(fault("HPE_INVALID_VERSION", "Invalid minor version"));
        }
        self.head.version.1 = byte - b'0';
        if !matches!(self.head.version, (0, 9) | (1, 0 | 1) | (2, 0)) {
            return Err(fault("HPE_INVALID_VERSION", "Invalid HTTP version"));
        }
        self.state = match self.kind {
            Kind::Reply => State::SpaceBeforeStatus,
            Kind::Request if self.head.method == "PRI" => State::Preface(0),
            Kind::Request => State::RequestLineEnd,
        };
        Ok(())
    }

    fn header(&mut self, byte: u8) -> Result<(), ParseError> {
        self.state = match self.state {
            State::FirstField if self.head.version == (0, 9) && matches!(byte, b'\t' | 0x0c) => {
                return Err(BAD_TARGET_SPACE);
            }
            State::FirstField if byte == b' ' => {
                return Err(fault("HPE_UNEXPECTED_SPACE", "Unexpected space after start line"));
            }
            State::FirstField | State::FieldStart if byte == b'\r' => State::HeadersLf,
            State::FirstField | State::FieldStart if byte == b'\n' => return Err(BAD_FIELD),
            State::FirstField | State::FieldStart | State::Field if is_token(byte) => {
                self.keep(byte.to_ascii_lowercase());
                State::Field
            }
            State::Field if byte == b':' => {
                self.count()?;
                self.has_turn = self.field_count + 1 == MAX_WAITING_FIELDS;
                self.field = std::mem::take(&mut self.word);
                self.check_field()?;
                State::ValueStart
            }
            State::Field if byte == b' ' && self.is_special_field() => return self.refuse(BAD_FIELD),
            State::FirstField | State::FieldStart | State::Field => return Err(BAD_TOKEN),
            State::ValueStart if matches!(byte, b' ' | b'\t') => State::ValueStart,
            State::ValueStart if byte == b'\r' => State::ValueStartLf,
            State::ValueStart if byte == b'\n' => return Err(BAD_VALUE),
            State::ValueStart => {
                self.state = State::Value(self.start_value(false)?);
                return self.value(byte);
            }
            State::ValueStartLf if byte == b'\n' => State::AfterEmptyValue,
            State::ValueStartLf => return Err(strict("Expected LF after CR")),
            State::AfterEmptyValue if matches!(byte, b' ' | b'\t') => return Err(BAD_VALUE),
            State::AfterValue if matches!(byte, b' ' | b'\t') => {
                return Err(fault("HPE_INVALID_HEADER_TOKEN", "Unexpected whitespace after header value"));
            }
            State::AfterEmptyValue | State::AfterValue => {
                if self.state == State::AfterEmptyValue {
                    self.start_value(true)?;
                }
                self.end_value();
                self.state = State::FieldStart;
                return self.header(byte);
            }
            State::Value(_) => return self.value(byte),
            State::ValueLf if byte == b'\n' => State::AfterValue,
            State::ValueLf => return Err(fault("HPE_LF_EXPECTED", "Missing expected LF after header value")),
            // State::HeadersLf
            _ if byte != b'\n' => return Err(strict("Expected LF after headers")),
            _ if self.flags.trailing => {
                self.head_size = 0;
                self.has_turn = self.field_count > 0;
                State::Done
            }
            _ => {
                self.has_turn = self.has_flushed;
                State::HeadersRead
            }
        };
        Ok(())
    }

    /// The names that llhttp reads itself. Only the text of an error depends on it here.
    fn is_special_field(&self) -> bool {
        const NAMES: [&[u8]; 5] =
            [b"connection", b"content-length", b"proxy-connection", b"transfer-encoding", b"upgrade"];
        NAMES.contains(&&*self.word)
    }

    fn check_field(&self) -> Result<(), ParseError> {
        let (code, reason) = match &*self.field {
            b"content-length" if self.flags.coding => {
                ("HPE_INVALID_CONTENT_LENGTH", "Content-Length can't be present with Transfer-Encoding")
            }
            b"transfer-encoding" if self.flags.length => {
                ("HPE_INVALID_TRANSFER_ENCODING", "Transfer-Encoding can't be present with Content-Length")
            }
            _ => return Ok(()),
        };
        Err(fault(code, reason))
    }

    /// The checks of a value at its start.
    fn start_value(&mut self, is_empty: bool) -> Result<Value, ParseError> {
        let flags = &mut self.flags;
        Ok(match &*self.field {
            b"content-length" if is_empty => return Err(fault("HPE_INVALID_CONTENT_LENGTH", "Empty Content-Length")),
            b"content-length" if flags.length => {
                return Err(fault("HPE_UNEXPECTED_CONTENT_LENGTH", "Duplicate Content-Length"));
            }
            b"content-length" => Value::Length,
            b"transfer-encoding" if is_empty => {
                return Err(fault("HPE_INVALID_TRANSFER_ENCODING", "Empty Transfer-Encoding"));
            }
            b"transfer-encoding" if flags.chunked && self.kind == Kind::Request => return Err(BAD_CODING),
            b"transfer-encoding" => {
                (flags.coding, flags.chunked) = (true, false);
                Value::Coding(0)
            }
            b"upgrade" => {
                flags.upgrade_header |= !is_empty;
                Value::General
            }
            _ => Value::General,
        })
    }

    fn value(&mut self, byte: u8) -> Result<(), ParseError> {
        let State::Value(kind) = self.state else { return self.header(byte) };
        if matches!(byte, b'\r' | b'\n') {
            self.count()?;
            if byte == b'\n' {
                return Err(no_carriage_return("Missing expected CR after header value"));
            }
            match kind {
                Value::Coding(place) if place == CHUNKED.len() => self.flags.chunked = true,
                Value::Length | Value::LengthSpaces => self.flags.length = true,
                _ => {}
            }
            self.state = State::ValueLf;
            return Ok(());
        }
        let next = match kind {
            Value::Length if byte.is_ascii_digit() => {
                let left = self.left.checked_mul(10).and_then(|left| left.checked_add(u64::from(byte - b'0')));
                let Some(left) = left else {
                    return self.refuse(fault("HPE_INVALID_CONTENT_LENGTH", "Content-Length overflow"));
                };
                self.left = left;
                Value::Length
            }
            Value::Length | Value::LengthSpaces if matches!(byte, b' ' | b'\t') => Value::LengthSpaces,
            Value::Length | Value::LengthSpaces => {
                return self.refuse(fault("HPE_INVALID_CONTENT_LENGTH", "Invalid character in Content-Length"));
            }
            _ if !is_text(byte) => return self.refuse(BAD_VALUE),
            Value::General => Value::General,
            Value::Coding(place) if place == CHUNKED.len() => match byte {
                b' ' => kind,
                b',' if self.kind == Kind::Request => return self.refuse(BAD_CODING),
                b',' => Value::CodingSpaces,
                _ => Value::CodingToken,
            },
            Value::Coding(place) if byte.eq_ignore_ascii_case(&CHUNKED[place]) => Value::Coding(place + 1),
            Value::CodingSpaces if matches!(byte, b' ' | b'\t') => Value::CodingSpaces,
            Value::CodingSpaces if byte.eq_ignore_ascii_case(&CHUNKED[0]) => Value::Coding(1),
            _ if byte == b',' => Value::CodingSpaces,
            _ => Value::CodingToken,
        };
        self.keep(byte);
        self.state = State::Value(next);
        Ok(())
    }

    fn end_value(&mut self) {
        self.field_count += 1;
        let mut value = std::mem::take(&mut self.word);
        while value.pop_if(|byte| matches!(byte, b' ' | b'\t')).is_some() {}
        let field = std::mem::take(&mut self.field);
        if matches!(&*field, b"connection" | b"proxy-connection") {
            for word in value.split(|byte| *byte == b',') {
                match &*word.trim_ascii().to_ascii_lowercase() {
                    b"keep-alive" => self.flags.keep_alive = true,
                    b"close" => self.flags.close = true,
                    b"upgrade" => self.flags.upgrade_word = true,
                    _ => {}
                }
            }
        }
        // ASB reads no trailer.
        if !self.flags.trailing && self.head.headers.len() < self.max_headers {
            self.head.headers.push((field.into_iter().map(char::from).collect(), value));
        }
    }

    fn chunk(&mut self, byte: u8) -> Result<(), ParseError> {
        const AFTER_NAME: ParseError = no_carriage_return("Missing expected CR after chunk extension name");
        const AFTER_VALUE: ParseError = no_carriage_return("Missing expected CR after chunk extension value");
        let next = match (self.state, byte) {
            (State::ChunkSizeStart | State::ChunkSize, _) if byte.is_ascii_hexdigit() => {
                let digit = char::from(byte).to_digit(16).map_or(0, u64::from);
                let left = self.left.checked_mul(16).and_then(|left| left.checked_add(digit));
                self.left = left.ok_or(fault("HPE_INVALID_CHUNK_SIZE", "Chunk size overflow"))?;
                State::ChunkSize
            }
            (State::ChunkSize, b'\r') => State::ChunkSizeLf,
            (State::ChunkSize, b'\n') => return Err(no_carriage_return("Missing expected CR after chunk size")),
            (State::ChunkSize, b';') => State::ExtensionStart,
            (State::ChunkSizeStart | State::ChunkSize, _) => {
                return Err(fault("HPE_INVALID_CHUNK_SIZE", "Invalid character in chunk size"));
            }
            (State::ChunkSizeLf, b'\n') => {
                (self.head_size, self.extensions_size) = (0, 0);
                self.flags.trailing = self.left == 0;
                if self.flags.trailing { State::FieldStart } else { State::ChunkData }
            }
            (State::ChunkSizeLf, _) => return Err(strict("Expected LF after chunk size")),
            (State::ExtensionStart, b' ' | b'\r') => {
                return Err(strict("Invalid character in chunk extensions"));
            }
            (State::ExtensionStart | State::ExtensionName, b'\n') => return self.refuse(AFTER_NAME),
            (State::ExtensionValue | State::ExtensionAfterQuoted, b'\n') => return self.refuse(AFTER_VALUE),
            (State::ExtensionStart | State::ExtensionName, b'=') => {
                self.count()?;
                State::ExtensionValue
            }
            (
                State::ExtensionStart | State::ExtensionName | State::ExtensionValue | State::ExtensionAfterQuoted,
                b';',
            ) => {
                self.count()?;
                State::ExtensionStart
            }
            (State::ExtensionName | State::ExtensionValue | State::ExtensionAfterQuoted, b'\r') => {
                self.count()?;
                State::ChunkSizeLf
            }
            (State::ExtensionStart | State::ExtensionName, _) if is_token(byte) => {
                self.uncounted += 1;
                State::ExtensionName
            }
            (State::ExtensionStart | State::ExtensionName, _) => {
                return Err(strict("Invalid character in chunk extensions name"));
            }
            (State::ExtensionValue, _) if is_token(byte) || byte == b'"' => {
                self.uncounted += 1;
                if byte == b'"' { State::ExtensionQuoted } else { State::ExtensionValue }
            }
            (State::ExtensionValue, _) => return Err(strict("Invalid character in chunk extensions value")),
            (State::ExtensionQuoted | State::ExtensionEscaped, _) if is_text(byte) => {
                self.uncounted += 1;
                match (self.state, byte) {
                    (State::ExtensionQuoted, b'"') => State::ExtensionAfterQuoted,
                    (State::ExtensionQuoted, b'\\') => State::ExtensionEscaped,
                    _ => State::ExtensionQuoted,
                }
            }
            (State::ExtensionQuoted, _) => {
                return Err(strict("Invalid character in chunk extensions quoted value"));
            }
            (State::ExtensionEscaped, _) => {
                return Err(strict("Invalid quoted-pair in chunk extensions quoted value"));
            }
            (State::ExtensionAfterQuoted, _) => {
                return Err(strict("Invalid character in chunk extensions quote value"));
            }
            (State::ChunkDataCr, b'\r') => State::ChunkDataLf,
            (State::ChunkDataCr, b'\n') => {
                return Err(no_carriage_return("Missing expected CR after chunk data"));
            }
            (State::ChunkDataLf, b'\n') => State::ChunkSizeStart,
            _ => return Err(strict("Expected LF after chunk data")),
        };
        self.state = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Event, Kind, Parser};

    fn latin1(bytes: &[u8]) -> String {
        bytes.iter().copied().map(char::from).collect()
    }

    /// `parse` of `make-http.mjs`.
    fn parse(kind: Kind, parts: &[Value], max_head: usize, no_body: bool) -> Vec<Value> {
        let mut parser = Parser::new(kind, max_head, 1000);
        let mut events: Vec<Value> = Vec::new();
        for part in parts.iter().map(Some).chain([None]) {
            let input: Vec<u8> =
                part.map_or("", |part| part.as_str().unwrap()).chars().map(|letter| letter as u8).collect();
            let mut at = 0;
            loop {
                let event = if part.is_some() { parser.next(&input, &mut at) } else { parser.finish() };
                let row = match event {
                    Ok(None) => break,
                    Ok(Some(Event::Begin)) => json!(["begin"]),
                    Ok(Some(Event::Head(head))) => {
                        parser.no_body = no_body;
                        let headers: Vec<_> =
                            head.headers.iter().map(|(name, value)| [name.clone(), latin1(value)]).collect();
                        let version = format!("{}.{}", head.version.0, head.version.1);
                        let target = latin1(&head.target);
                        let is_other = super::OTHER_METHODS.contains(&&*head.method);
                        let method = if is_other { "RTSP" } else { &*head.method };
                        json!(["head", method, target, head.status, version, headers, head.keep_alive])
                    }
                    Ok(Some(Event::Body(range))) => {
                        let text = latin1(&input[range]);
                        match events.last_mut() {
                            Some(last) if last[0] == "body" => {
                                last[1] = (last[1].as_str().unwrap().to_owned() + &text).into();
                                continue;
                            }
                            _ => json!(["body", text]),
                        }
                    }
                    Ok(Some(Event::Turn)) => continue,
                    Ok(Some(Event::End)) => json!(["end"]),
                    Err(error) => {
                        events.push(json!(["error", error.code, error.reason]));
                        return events;
                    }
                };
                events.push(row);
            }
        }
        events
    }

    #[test]
    fn the_parser_gives_the_events_and_the_errors_of_node() {
        let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/http.json");
        let file = std::env::var("ASB_HTTP_VALUES").unwrap_or_else(|_| default.into());
        let values: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let rows = values["messages"].as_array().unwrap();
        assert!(rows.len() > 100);
        let failures: Vec<String> = rows
            .iter()
            .filter_map(|row| {
                let kind = if row[0] == "request" { Kind::Request } else { Kind::Reply };
                let max_head = row[2].as_u64().unwrap() as usize;
                let got = Value::from(parse(kind, row[1].as_array().unwrap(), max_head, row[3] == true));
                (got != row[4]).then(|| format!("{} {}\n  got    {got}\n  wanted {}", row[0], row[1], row[4]))
            })
            .collect();
        assert!(
            failures.is_empty(),
            "{} of {} differ\n{}",
            failures.len(),
            rows.len(),
            failures[..failures.len().min(25)].join("\n")
        );
    }
}
