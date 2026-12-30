//! A request and the reply to it, as a handler sees them.

use std::collections::VecDeque;
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use asb_core::{js, local_http};
use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::{Response as HttpResponse, StatusCode};
use serde_json::Value;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

use super::flag::Flag;
use super::server::Shared;

/// The other side of a connection.
#[derive(Debug)]
pub struct Peer {
    pub address: SocketAddr,
    /// The client certificate of a TLS connection (DER). Nothing checked it.
    pub certificate: Option<Vec<u8>>,
}

pub struct Request {
    pub method: String,
    /// The target as the client sent it; `RequestUrl::parse` reads it.
    pub target: String,
    pub peer: Rc<Peer>,
    pub body: RequestBody,
    pub(super) headers: HeaderMap,
}

impl Request {
    /// All values of this header in one text, so a request with two `Host` lines never passes the check of the host.
    pub fn header(&self, name: &str) -> Option<String> {
        header_text(&self.headers, name)
    }
}

/// The values of a header as Latin-1, joined with a comma.
pub(super) fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(name).iter().map(|value| latin1(value.as_bytes())).reduce(|all, value| all + ", " + &value)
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

/// The connection ended before the body was complete. No reply gets to the client any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Aborted;

impl std::fmt::Display for Aborted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("aborted")
    }
}

impl std::error::Error for Aborted {}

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

/// The parts of a body that wait for a handler. When all places are full, the connection reads no more.
const WAITING_PARTS: usize = 16;

/// The body of a request. What the handler leaves is read away, so a client that still sends gets its reply, and the next request too.
pub struct RequestBody(mpsc::Receiver<Result<Bytes, Aborted>>);

impl RequestBody {
    /// Reads the body in its own task until its end, or until the last reply of the connection is out.
    pub(super) fn new(mut body: Incoming, shared: Rc<Shared>) -> Self {
        let (parts, receiver) = mpsc::channel(WAITING_PARTS);
        let number = shared.request_started(!body.is_end_stream());
        if !body.is_end_stream() {
            let own = shared.clone();
            let read = async move {
                while let Some(frame) = body.frame().await {
                    let Ok(frame) = frame else {
                        own.closed.set();
                        let _ = parts.send(Err(Aborted)).await;
                        return;
                    };
                    if let Ok(part) = frame.into_data() {
                        // With no handler that takes it, the part goes away.
                        let _ = parts.send(Ok(part)).await;
                    }
                }
                own.body_ended(number);
            };
            tokio::task::spawn_local(async move {
                tokio::select! {
                    biased;
                    () = read => {}
                    // Without a reader of the body, hyper ends the connection at its next turn.
                    () = shared.last_reply_sent.wait() => shared.changed.notify_one(),
                }
            });
        }
        Self(receiver)
    }

    /// The next part of the body, or `None` at its end.
    pub async fn chunk(&mut self) -> Option<Result<Bytes, Aborted>> {
        self.0.recv().await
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

/// The way of a handler to its client. A response that is dropped with no reply ends the connection.
pub struct Response {
    pub(super) reply: oneshot::Sender<(Reply, Rc<Flag>)>,
    pub(super) shared: Rc<Shared>,
}

impl Response {
    pub fn send(self, reply: Reply) -> Sent {
        let done = Rc::<Flag>::default();
        // After the cut, only the replies that came before it go out.
        if !self.shared.cut.is_set() {
            // A client that left gets nothing.
            let _ = self.reply.send((reply, done.clone()));
        }
        Sent { done, shared: self.shared }
    }

    /// Ends the connection with no reply.
    pub fn destroy(self) {}

    /// The client left.
    pub fn is_closed(&self) -> bool {
        self.shared.closed.is_set()
    }

    /// Waits until the client leaves.
    pub async fn closed(&self) {
        self.shared.closed.wait().await;
    }
}

/// A reply on its way.
pub struct Sent {
    done: Rc<Flag>,
    shared: Rc<Shared>,
}

impl Sent {
    /// Waits until the whole reply went to the system, or the client left.
    pub async fn done(self) {
        tokio::select! {
            () = self.done.wait() => {}
            () = self.shared.closed.wait() => {}
        }
    }
}

/// A status, headers, and a body.
pub struct Reply(pub(super) HttpResponse<Content>);

pub(super) enum Content {
    Whole(Bytes),
    Stream(StreamBody),
}

impl Reply {
    /// A reply with an empty body.
    pub fn new(status: u16) -> Self {
        let mut reply = HttpResponse::new(Content::Whole(Bytes::new()));
        *reply.status_mut() = StatusCode::from_u16(status).expect("a status of ASB");
        Self(reply)
    }

    /// Sets a header. The name is in lower case.
    pub fn header(mut self, name: &'static str, value: &str) -> Self {
        let value = header_bytes(value).and_then(|bytes| HeaderValue::from_bytes(&bytes).ok());
        self.0.headers_mut().insert(HeaderName::from_static(name), value.expect("a header text of ASB"));
        self
    }

    pub fn sized(mut self, body: impl Into<Vec<u8>>) -> Self {
        *self.0.body_mut() = Content::Whole(body.into().into());
        self
    }

    pub fn stream(mut self, body: StreamBody) -> Self {
        *self.0.body_mut() = Content::Stream(body);
        self
    }
}

/// The body of a reply for hyper, which drops it when all of it is in its buffer.
pub(super) struct ReplyBody {
    pub content: Content,
    pub done: Rc<Flag>,
    pub shared: Rc<Shared>,
}

impl Body for ReplyBody {
    type Data = Bytes;
    type Error = Aborted;

    fn poll_frame(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Aborted>>> {
        match &mut self.content {
            Content::Whole(body) => Poll::Ready(
                Some(std::mem::take(body)).filter(|body| !body.is_empty()).map(|body| Ok(Frame::data(body))),
            ),
            Content::Stream(StreamBody(parts)) => parts.poll_recv(context).map(|part| match part {
                Some(Piece::Data(part)) => Some(Ok(Frame::data(part))),
                Some(Piece::End) => None,
                // The writer left before the end, so hyper cuts the reply.
                None => Some(Err(Aborted)),
            }),
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(&self.content, Content::Whole(body) if body.is_empty())
    }

    fn size_hint(&self) -> SizeHint {
        match &self.content {
            Content::Whole(body) => SizeHint::with_exact(body.len() as u64),
            Content::Stream(_) => SizeHint::default(),
        }
    }
}

impl Drop for ReplyBody {
    fn drop(&mut self) {
        self.shared.unflushed.set(Some(self.done.clone()));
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

enum Piece {
    Data(Bytes),
    End,
}

/// A body that is written in parts.
pub struct StreamBody(mpsc::UnboundedReceiver<Piece>);

/// The writing end of a `StreamBody`. When it goes away without `end`, the connection is cut, so the client sees that the reply is
/// not complete.
#[derive(Clone)]
pub struct StreamSender(mpsc::UnboundedSender<Piece>);

pub fn stream() -> (StreamSender, StreamBody) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (StreamSender(sender), StreamBody(receiver))
}

impl StreamSender {
    /// Never waits. `false` when the client left.
    pub fn write(&self, data: impl Into<Bytes>) -> bool {
        self.0.send(Piece::Data(data.into())).is_ok()
    }

    pub fn end(self) {
        let _ = self.0.send(Piece::End);
    }

    /// Waits until the client leaves.
    pub async fn closed(&self) {
        self.0.closed().await;
    }
}
