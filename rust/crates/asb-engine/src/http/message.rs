//! A request and the reply to it, as a handler sees them.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::rc::Rc;

use asb_core::{js, local_http};
use hyper::StatusCode;
use hyper::body::Bytes;
use serde_json::Value;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, oneshot};

use super::flag::Flag;
use super::parser::Head;

/// The other side of a connection.
#[derive(Debug)]
pub struct Peer {
    pub address: SocketAddr,
    /// `socket.getPeerCertificate(true).raw`: the client certificate of a TLS connection (DER). Nothing checked it.
    pub certificate: Option<Vec<u8>>,
}

pub struct Request {
    pub method: String,
    /// `request.url`; `RequestUrl::parse` reads it.
    pub target: String,
    pub peer: Rc<Peer>,
    pub body: RequestBody,
    pub(super) headers: Headers,
}

impl Request {
    /// `request.headers[name]`
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name)
    }
}

/// The headers of a message, with names in lower case.
#[derive(Debug, Default)]
pub(super) struct Headers(pub Vec<(String, Vec<u8>)>);

impl Headers {
    /// The text of a header as Node.js gives it: Latin-1, and one text for a header that is there more than one time.
    pub fn get(&self, name: &str) -> Option<String> {
        // The headers with one value: the first one counts.
        const FIRST: [&str; 18] = [
            "age",
            "authorization",
            "content-length",
            "content-type",
            "etag",
            "expires",
            "from",
            "host",
            "if-modified-since",
            "if-unmodified-since",
            "last-modified",
            "location",
            "max-forwards",
            "proxy-authorization",
            "referer",
            "retry-after",
            "server",
            "user-agent",
        ];
        let mut values = self.0.iter().filter(|(key, _)| key == name).map(|(_, value)| latin1(value));
        if FIRST.contains(&name) {
            return values.next();
        }
        let separator = if name == "cookie" { "; " } else { ", " };
        values.reduce(|joined, value| joined + separator + &value)
    }
}

pub(super) fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// The bytes of a header text, one for each character. `None` for a text that Node.js refuses (`checkInvalidHeaderChar`).
pub(super) fn header_bytes(text: &str) -> Option<Vec<u8>> {
    text.chars()
        .map(|letter| u8::try_from(letter).ok().filter(|byte| *byte == b'\t' || (*byte >= b' ' && *byte != 0x7f)))
        .collect()
}

/// How the connection and the handler of a request wake each other.
#[derive(Default)]
pub(super) struct Shared {
    /// For the connection: a reply, a part of one, or room for more of a request.
    pub changed: Notify,
    /// The bytes of replies that the connection did not take yet: `outgoingData`.
    pub waiting: Cell<usize>,
    pub closed: Flag,
    /// The server ended all its connections: what a handler gives from now on goes nowhere.
    pub cut: Flag,
}

/// The connection ended before the body was complete. No reply gets to the client any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Aborted;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BytesError {
    TooLarge,
    Aborted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonError {
    Body(local_http::BodyError),
    Aborted,
}

/// The size at which a stream of Node.js 24 says that it is full.
pub(super) const HIGH_WATER_MARK: usize = 64 * 1024;

/// What came of a body and is not read yet.
#[derive(Default)]
pub(super) struct Incoming {
    parts: RefCell<VecDeque<Bytes>>,
    size: Cell<usize>,
    /// How the body ended.
    end: Cell<Option<Result<(), Aborted>>>,
    /// Nobody reads it, so what comes goes away.
    unread: Cell<bool>,
    /// The handler asked for a part.
    pub consumed: Cell<bool>,
    arrived: Notify,
}

impl Incoming {
    pub fn push(&self, part: &[u8]) {
        if !self.unread.get() {
            self.size.set(self.size.get() + part.len());
            self.parts.borrow_mut().push_back(Bytes::copy_from_slice(part));
            self.arrived.notify_one();
        }
    }

    pub fn end(&self, result: Result<(), Aborted>) {
        if self.end.get().is_none() {
            self.end.set(Some(result));
            self.arrived.notify_one();
        }
    }

    /// A complete body does not stop the reading: the end of the client can come after it.
    pub fn is_full(&self) -> bool {
        self.end.get().is_none() && self.size.get() >= HIGH_WATER_MARK
    }

    /// `request.resume()` and `request._dump()`
    pub fn drop_parts(&self) {
        self.unread.set(true);
        self.size.set(0);
        self.parts.borrow_mut().clear();
    }
}

/// The body of a request. The connection reads away what the handler leaves, so the next request on it gets its reply.
pub struct RequestBody {
    pub(super) incoming: Rc<Incoming>,
    pub(super) shared: Rc<Shared>,
}

impl RequestBody {
    /// The next part of the body, or `None` at its end.
    pub async fn chunk(&mut self) -> Option<Result<Bytes, Aborted>> {
        let incoming = &*self.incoming;
        incoming.consumed.set(true);
        loop {
            let part = incoming.parts.borrow_mut().pop_front();
            if let Some(part) = part {
                let was_full = incoming.is_full();
                incoming.size.set(incoming.size.get() - part.len());
                if was_full && !incoming.is_full() {
                    self.shared.changed.notify_one();
                }
                return Some(Ok(part));
            }
            if let Some(end) = incoming.end.get() {
                return end.err().map(Err);
            }
            incoming.arrived.notified().await;
        }
    }

    /// The whole body. An error comes at the first byte over the limit.
    pub async fn bytes(&mut self, limit: usize) -> Result<Vec<u8>, BytesError> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.chunk().await {
            let chunk = chunk.map_err(|Aborted| BytesError::Aborted)?;
            if bytes.len() + chunk.len() > limit {
                return Err(BytesError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// `readJsonBody(request, limit)`: the limit counts UTF-16 units. A lone surrogate becomes U+FFFD, so a body with text that ASB sends on
    /// or compares needs `json_lossless`.
    pub async fn json(&mut self, limit: usize) -> Result<Value, JsonError> {
        self.json_body(limit).await?.finish().map_err(JsonError::Body)
    }

    pub async fn json_lossless(&mut self, limit: usize) -> Result<js::Lossless, JsonError> {
        self.json_body(limit).await?.finish_lossless().map_err(JsonError::Body)
    }

    async fn json_body(&mut self, limit: usize) -> Result<local_http::JsonBody, JsonError> {
        let mut body = local_http::JsonBody::new(limit);
        while let Some(chunk) = self.chunk().await {
            body.push(&chunk.map_err(|Aborted| JsonError::Aborted)?).map_err(JsonError::Body)?;
        }
        Ok(body)
    }
}

impl Drop for RequestBody {
    fn drop(&mut self) {
        self.incoming.drop_parts();
        self.shared.changed.notify_one();
    }
}

/// `response`: the way of a handler to its client. A response that is dropped with no reply cuts the connection.
pub struct Response {
    /// `None` after the reply.
    pub(super) reply: Option<oneshot::Sender<(Reply, Rc<Flag>)>>,
    pub(super) shared: Rc<Shared>,
}

impl Response {
    pub fn send(mut self, reply: impl Into<Reply>) -> Sent {
        let done = Rc::new(Flag::default());
        let mut reply = reply.into();
        if let Content::Stream(body) = &mut reply.body {
            body.connect(self.shared.clone());
        }
        self.shared.waiting.update(|waiting| waiting + reply.size());
        // A client that left gets nothing, and its reply is done.
        let sender = self.reply.take().filter(|_| !self.shared.cut.is_set());
        if sender.is_none_or(|sender| sender.send((reply, done.clone())).is_err()) {
            done.set();
        }
        Sent { done }
    }

    /// `request.socket.destroy()`: ends the connection with no reply.
    pub fn destroy(self) {}

    /// `response.destroyed`: the client left.
    pub fn is_closed(&self) -> bool {
        self.shared.closed.is_set()
    }

    /// Waits until the client leaves.
    pub async fn closed(&self) {
        self.shared.closed.wait().await;
    }
}

impl Drop for Response {
    fn drop(&mut self) {
        self.reply = None;
        self.shared.changed.notify_one();
    }
}

/// A reply on its way.
pub struct Sent {
    done: Rc<Flag>,
}

impl Sent {
    /// Waits for `finish` or `close` of the response: the whole reply went to the system, or the client left.
    pub async fn done(self) {
        self.done.wait().await;
    }
}

/// A status, headers, and a body.
pub struct Reply {
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body: Content,
}

enum Content {
    /// The length is not in the head: `writeHead(status, headers)` and then `end(body)`.
    Chunked(Vec<u8>),
    /// The length is in the head: `end(body)` of a `Buffer` with no `writeHead`.
    Sized(Vec<u8>),
    Stream(StreamBody),
}

impl Reply {
    /// An empty body with no length in the head: `writeHead(status)` and `end()`.
    pub fn new(status: u16) -> Self {
        Self { status, headers: Vec::new(), body: Content::Chunked(Vec::new()) }
    }

    /// `response.setHeader(name, value)`. The name is in lower case.
    pub fn header(mut self, name: &'static str, value: &str) -> Self {
        let value = header_bytes(value).expect("a header text of ASB");
        match self.headers.iter_mut().find(|(key, _)| key == name) {
            Some((_, old)) => *old = value,
            None => self.headers.push((name.into(), value)),
        }
        self
    }

    /// `setHeader` before the route: a header that the reply has already stays.
    pub fn default_header(self, name: &'static str, value: &str) -> Self {
        if self.headers.iter().any(|(key, _)| key == name) { self } else { self.header(name, value) }
    }

    pub fn chunked(self, body: impl Into<Vec<u8>>) -> Self {
        Self { body: Content::Chunked(body.into()), ..self }
    }

    pub fn sized(self, body: impl Into<Vec<u8>>) -> Self {
        Self { body: Content::Sized(body.into()), ..self }
    }

    pub fn stream(self, body: StreamBody) -> Self {
        Self { body: Content::Stream(body), ..self }
    }

    /// Its bytes without the parts of a stream, which count on their own.
    pub(super) fn size(&self) -> usize {
        /// About the lines that the connection adds.
        const ADDED: usize = 130;
        let headers: usize = self.headers.iter().map(|(name, value)| name.len() + value.len() + 4).sum();
        let body = match &self.body {
            Content::Chunked(body) | Content::Sized(body) => body.len(),
            Content::Stream(_) => 0,
        };
        ADDED + headers + body
    }
}

/// `sendJson(response, status, body)`: `local_http::send_json` gives such a reply, and Node.js sends it chunked.
impl From<hyper::Response<Vec<u8>>> for Reply {
    fn from(response: hyper::Response<Vec<u8>>) -> Self {
        let (head, body) = response.into_parts();
        let headers =
            head.headers.iter().map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec())).collect();
        Self { status: head.status.as_u16(), headers, body: Content::Chunked(body) }
    }
}

/// What the framing of a reply depends on.
#[derive(Clone, Copy)]
pub(super) struct Asked {
    is_head: bool,
    is_1_1: bool,
    keep_alive: bool,
    /// `TE: chunked`, for a client with another version.
    takes_chunks: bool,
}

impl Asked {
    pub fn new(head: &Head, headers: &Headers) -> Self {
        Self {
            is_head: head.method == "HEAD",
            // As Node.js compares it: 2.0 is not 1.1.
            is_1_1: head.version == (1, 1),
            keep_alive: head.keep_alive,
            takes_chunks: headers.get("te").is_some_and(|value| has_word(&value, "chunked")),
        }
    }
}

/// A reply on its way out.
pub(super) struct Outgoing {
    /// It goes out with the first part of the body: `_headerSent`.
    head: Option<Vec<u8>>,
    body: Option<Content>,
    chunked: bool,
    has_body: bool,
    /// The connection ends after it: `_last`.
    pub is_last: bool,
    pub done: Rc<Flag>,
}

/// What `Outgoing::write` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Written {
    /// The writer of the stream gives more later.
    Part,
    /// The limit came first, and the stream can have more.
    Full,
    All,
    /// The writer of the stream left.
    Cut,
}

impl Outgoing {
    /// `_storeHeader` of Node.js.
    pub fn new(reply: Reply, done: Rc<Flag>, asked: Asked, keep_alive_seconds: Option<u64>) -> Self {
        let Reply { status, headers, body } = reply;
        let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status)).into_bytes();
        for (name, value) in &headers {
            head.extend([name.as_bytes(), &b": "[..], value, &b"\r\n"[..]].concat());
        }
        let mut add = |line: &str| head.extend([line, "\r\n"].concat().bytes());
        let given = |name: &str| headers.iter().find(|(key, _)| key == name).map(|(_, value)| latin1(value));
        if given("date").is_none() {
            add(&format!("Date: {}", utc_date(js::now_ms())));
        }
        let has_body = !asked.is_head && !matches!(status, 100..=199 | 204 | 304);
        let has_length = given("content-length").is_some();
        let coding = given("transfer-encoding");
        let can_chunk = asked.is_1_1 || asked.takes_chunks;
        let mut is_last = false;
        match given("connection") {
            Some(value) => is_last = has_word(&value, "close"),
            None if asked.keep_alive && (has_length || can_chunk) => {
                if let Some(seconds) = keep_alive_seconds {
                    add("Connection: keep-alive");
                    if given("keep-alive").is_none() {
                        add(&format!("Keep-Alive: timeout={seconds}"));
                    }
                }
            }
            None => {
                is_last = true;
                add("Connection: close");
            }
        }
        let mut chunked = coding.as_ref().is_some_and(|value| has_word(value, "chunked"));
        if !has_length && coding.is_none() && has_body {
            match &body {
                _ if !can_chunk => is_last = true,
                Content::Sized(body) => add(&format!("Content-Length: {}", body.len())),
                _ => {
                    add("Transfer-Encoding: chunked");
                    chunked = true;
                }
            }
        }
        add("");
        Self { head: Some(head), body: Some(body), chunked: chunked && has_body, has_body, is_last, done }
    }

    /// Adds the `100 Continue` of a request that waited for the replies before it. Node.js puts the head of a sized body before all that
    /// waits (`_send` of `_http_outgoing.js`).
    pub fn add_continue(&mut self, line: &[u8]) {
        let is_sized = self.has_body && matches!(&self.body, Some(Content::Sized(body)) if !body.is_empty());
        if let Some(head) = &mut self.head {
            let at = if is_sized { head.len() } else { 0 };
            head.splice(at..at, line.iter().copied());
        }
    }

    pub fn is_head_sent(&self) -> bool {
        self.head.is_none()
    }

    /// Moves what is ready to `out`, at most about `limit` bytes.
    pub fn write(&mut self, out: &mut Output, limit: usize) -> Written {
        loop {
            let part = match &mut self.body {
                None => return Written::All,
                Some(Content::Chunked(body) | Content::Sized(body)) => Some(Bytes::from(std::mem::take(body))),
                Some(Content::Stream(_)) if out.size >= limit => return Written::Full,
                Some(Content::Stream(stream)) => match stream.take() {
                    Ok(part) => Some(part),
                    Err(Written::All) => None,
                    Err(state) => return state,
                },
            };
            let is_end = part.is_none() || !matches!(self.body, Some(Content::Stream(_)));
            if self.has_body || is_end {
                out.push(self.head.take().unwrap_or_default().into());
            }
            if let Some(part) = part.filter(|part| self.has_body && !part.is_empty()) {
                if self.chunked {
                    out.push(format!("{:x}\r\n", part.len()).into());
                }
                out.push(part);
                if self.chunked {
                    out.push(Bytes::from_static(b"\r\n"));
                }
            }
            if is_end {
                if self.chunked {
                    out.push(Bytes::from_static(b"0\r\n\r\n"));
                }
                self.body = None;
            }
        }
    }
}

/// The bytes on their way to the socket.
#[derive(Default)]
pub(super) struct Output {
    pub parts: VecDeque<Bytes>,
    pub size: usize,
    /// A TLS stream can keep bytes after a write.
    pub needs_flush: bool,
}

impl Output {
    pub fn push(&mut self, part: Bytes) {
        if !part.is_empty() {
            self.size += part.len();
            self.needs_flush = true;
            self.parts.push_back(part);
        }
    }

    /// Writes all of it. It can stop at each `await` and go on in another call.
    pub async fn write_to(&mut self, stream: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        while !self.parts.is_empty() {
            let slices: Vec<IoSlice<'_>> = self.parts.iter().take(16).map(|part| IoSlice::new(part)).collect();
            let mut count = stream.write_vectored(&slices).await?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            self.size -= count;
            while let Some(first) = self.parts.front_mut().filter(|_| count > 0) {
                let size = first.len().min(count);
                let _ = first.split_to(size);
                count -= size;
                if first.is_empty() {
                    self.parts.pop_front();
                }
            }
        }
        if self.needs_flush {
            stream.flush().await?;
            self.needs_flush = false;
        }
        Ok(())
    }
}

/// `http.STATUS_CODES` of Node.js
fn reason(status: u16) -> &'static str {
    match status {
        // The crate has another text, or none.
        203 => "Non-Authoritative Information",
        418 => "I'm a Teapot",
        509 => "Bandwidth Limit Exceeded",
        _ => {
            let known = StatusCode::from_u16(status).ok().and_then(|status| status.canonical_reason());
            known.unwrap_or("unknown")
        }
    }
}

/// `new Date(ms).toUTCString()`
fn utc_date(ms: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let text = js::to_iso_string(ms as f64).unwrap_or_default();
    let part = |from: usize, to: usize| text.get(from..to).unwrap_or_default();
    let month = part(5, 7).parse().unwrap_or(1_usize);
    let day = DAYS[ms.div_euclid(24 * 60 * 60 * 1000).rem_euclid(7) as usize];
    format!("{day}, {} {} {} {} GMT", part(8, 10), MONTHS[month - 1], part(0, 4), part(11, 19))
}

/// `/(?:^|\W)<word>(?:$|\W)/i`
pub(super) fn has_word(text: &str, word: &str) -> bool {
    let is_word = |letter: char| letter.is_ascii_alphanumeric() || letter == '_';
    let text = text.to_ascii_lowercase();
    text.match_indices(word)
        .any(|(at, _)| !text[..at].ends_with(is_word) && !text[at + word.len()..].starts_with(is_word))
}

impl std::fmt::Display for Aborted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("aborted")
    }
}

impl std::error::Error for Aborted {}

enum Piece {
    Data(Bytes),
    End,
}

/// A body that is written in parts: `response.write(text)`.
pub struct StreamBody {
    receiver: mpsc::UnboundedReceiver<Piece>,
    state: Rc<StreamState>,
}

#[derive(Default)]
struct StreamState {
    /// The bytes that the connection did not take yet.
    waiting: Cell<usize>,
    drained: Flag,
    /// The connection that takes the parts; `None` before `Response::send`.
    shared: RefCell<Option<Rc<Shared>>>,
}

impl StreamState {
    fn add(&self, size: usize) {
        self.waiting.update(|waiting| waiting + size);
        if let Some(shared) = &*self.shared.borrow() {
            shared.waiting.update(|waiting| waiting + size);
        }
    }

    fn remove(&self, size: usize) {
        self.waiting.update(|waiting| waiting - size);
        if let Some(shared) = &*self.shared.borrow() {
            shared.waiting.update(|waiting| waiting - size);
        }
    }

    fn is_cut(&self) -> bool {
        self.shared.borrow().as_ref().is_some_and(|shared| shared.cut.is_set())
    }

    fn wake(&self) {
        if let Some(shared) = &*self.shared.borrow() {
            shared.changed.notify_one();
        }
    }
}

impl StreamBody {
    fn connect(&self, shared: Rc<Shared>) {
        shared.waiting.update(|waiting| waiting + self.state.waiting.get());
        *self.state.shared.borrow_mut() = Some(shared);
    }

    fn take(&mut self) -> Result<Bytes, Written> {
        match self.receiver.try_recv() {
            Ok(Piece::Data(bytes)) => {
                self.state.remove(bytes.len());
                if self.state.waiting.get() == 0 {
                    self.state.drained.set();
                }
                Ok(bytes)
            }
            Ok(Piece::End) => Err(Written::All),
            Err(mpsc::error::TryRecvError::Empty) => Err(Written::Part),
            Err(mpsc::error::TryRecvError::Disconnected) => Err(Written::Cut),
        }
    }
}

impl Drop for StreamBody {
    fn drop(&mut self) {
        self.state.remove(self.state.waiting.get());
    }
}

/// The writing end of a `StreamBody`. When it goes away without `end`, the connection is cut, so the client sees that the reply is
/// not complete (`response.destroy()`).
#[derive(Clone)]
pub struct StreamSender {
    /// `None` only while it goes away.
    sender: Option<mpsc::UnboundedSender<Piece>>,
    state: Rc<StreamState>,
}

pub fn stream() -> (StreamSender, StreamBody) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let state = Rc::new(StreamState::default());
    (StreamSender { sender: Some(sender), state: state.clone() }, StreamBody { receiver, state })
}

impl StreamSender {
    fn send(&self, piece: Piece) -> bool {
        let sent = !self.state.is_cut() && self.sender.as_ref().is_some_and(|sender| sender.send(piece).is_ok());
        self.state.wake();
        sent
    }

    /// `response.write(data)`: never waits. `false` when the client left.
    pub fn write(&self, data: impl Into<Bytes>) -> bool {
        let data = data.into();
        // An empty chunk is the end of a chunked body.
        if data.is_empty() {
            return self.sender.as_ref().is_some_and(|sender| !sender.is_closed());
        }
        let size = data.len();
        let sent = self.send(Piece::Data(data));
        if sent {
            self.state.add(size);
            self.state.drained.clear();
        }
        sent
    }

    /// Waits until the connection took all data. A copy of a long reply calls it after each write, so it needs little memory.
    pub async fn drained(&self) {
        if self.state.waiting.get() == 0 {
            return;
        }
        tokio::select! {
            () = self.state.drained.wait() => {}
            () = self.closed() => {}
        }
    }

    /// `response.end()`
    pub fn end(self) {
        self.send(Piece::End);
    }

    /// Waits until the client leaves: `request.on('close')`.
    pub async fn closed(&self) {
        if let Some(sender) = &self.sender {
            sender.closed().await;
        }
    }
}

impl Drop for StreamSender {
    fn drop(&mut self) {
        self.sender = None;
        self.state.wake();
    }
}
