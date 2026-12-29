//! One connection of a server: the order of its replies, the refusals, the time limits, and its end, as `_http_server.js` of Node.js 24.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Waker};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::flag::Flag;
use super::message::{
    Aborted, Asked, HIGH_WATER_MARK, Headers, Incoming, Outgoing, Output, Peer, Reply, Request, RequestBody, Response,
    Shared, Written, has_word, latin1,
};
use super::parser::{Event, Head, Kind, ParseError, Parser};
use super::server::{Handler, ServerSettings};

/// How long a connection that ends reads what the client still sends. A close with unread data resets the connection, and the client can
/// then lose the reply. Node.js closes at once.
const LINGER: Duration = Duration::from_secs(1);

/// How a connection ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// `socket.end()`: after all that is written.
    Shut,
    /// `socket.destroy()`
    Cut,
    /// `socketOnError`: a status line, `Connection: close`, and nothing more; a reply that has started is cut.
    Bare(&'static str),
}

const TIMEOUT: End = End::Bare("408 Request Timeout");
/// The text of Bun.
const TOO_LARGE: End = End::Bare("413 Request Entity Too Large");

fn refusal(error: ParseError) -> End {
    End::Bare(match error.code {
        "HPE_HEADER_OVERFLOW" => "431 Request Header Fields Too Large",
        "HPE_CHUNK_EXTENSIONS_OVERFLOW" => "413 Payload Too Large",
        _ => "400 Bad Request",
    })
}

/// A request that has no complete reply yet.
struct Exchange {
    asked: Asked,
    incoming: Rc<Incoming>,
    /// `100 Continue`, while the replies of other requests go first.
    before: &'static [u8],
    reply: Answer,
}

enum Answer {
    Expected(oneshot::Receiver<(Reply, Rc<Flag>)>),
    Started(Outgoing),
}

/// The requests of a connection. The handlers learn that the client left when this goes away, also when the task of the connection stops.
struct Open {
    shared: Rc<Shared>,
    /// The oldest one first; its reply goes out now.
    exchanges: VecDeque<Exchange>,
    /// The body that comes now.
    incoming: Rc<Incoming>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.shared.closed.set();
        self.incoming.end(Err(Aborted));
        for exchange in &mut self.exchanges {
            match &mut exchange.reply {
                Answer::Started(reply) => reply.done.set(),
                // A reply that waits behind another one.
                Answer::Expected(receiver) => {
                    if let Ok((_, done)) = receiver.try_recv() {
                        done.set();
                    }
                }
            }
        }
    }
}

struct Connection<S> {
    settings: ServerSettings,
    handler: Handler,
    is_secure: bool,
    /// TLS took bytes since the last packet came. Node.js then holds the next ones until the packet is read, and loses them with an error.
    has_written: bool,
    /// The last reply is out, and the rest of its packet gets none.
    is_ending: bool,
    peer: Rc<Peer>,
    writer: WriteHalf<S>,
    out: Output,
    parser: Parser,
    open: Open,
    /// `last_message_start_`: the start of the request that is not complete.
    message_start: Option<Instant>,
    head_done: bool,
    /// The last byte in either direction, when the last reply is complete and no new head came.
    idle_since: Option<Instant>,
}

/// Serves the requests of one connection, in TLS or not. `stopping` is set when the server takes no new requests, and `shared.cut` when it ends all
/// connections.
pub(super) async fn serve<S>(
    stream: S,
    is_secure: bool,
    peer: Peer,
    settings: ServerSettings,
    handler: Handler,
    stopping: Rc<Flag>,
    shared: Rc<Shared>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut reader, writer) = tokio::io::split(stream);
    let mut connection = Connection {
        settings,
        handler,
        is_secure,
        has_written: false,
        is_ending: false,
        peer: Rc::new(peer),
        writer,
        out: Output::default(),
        parser: Parser::new(Kind::Request, settings.max_head_bytes, settings.max_headers),
        open: Open { shared, exchanges: VecDeque::new(), incoming: Rc::default() },
        message_start: Some(Instant::now()),
        head_done: false,
        idle_since: None,
    };
    let end = connection.run(&mut reader, &stopping).await;
    let has_started = connection.has_started_reply();
    let Connection { mut writer, mut out, open, .. } = connection;
    match end {
        End::Cut => return,
        End::Bare(_) if has_started => return,
        End::Bare(status) => {
            drop(open);
            out.push(format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n").into());
            if !matches!(tokio::time::timeout(LINGER, out.write_to(&mut writer)).await, Ok(Ok(()))) {
                return;
            }
        }
        End::Shut => {
            if out.write_to(&mut writer).await.is_err() {
                return;
            }
            drop(open);
        }
    }
    linger(tokio::io::join(reader, writer)).await;
}

/// Ends the connection after all that is written.
pub(super) async fn linger(mut stream: impl AsyncRead + AsyncWrite + Unpin) {
    let _ = tokio::time::timeout(LINGER, async {
        stream.shutdown().await?;
        let mut rest = vec![0; 16 * 1024];
        while stream.read(&mut rest).await? > 0 {}
        io::Result::Ok(())
    })
    .await;
}

impl<S: AsyncRead + AsyncWrite + Unpin> Connection<S> {
    async fn run(&mut self, reader: &mut ReadHalf<S>, stopping: &Flag) -> End {
        let shared = self.open.shared.clone();
        // What Node.js reads at once.
        let mut buffer = vec![0; if self.is_secure { 16 } else { 64 } * 1024];
        loop {
            // The handlers take what came, as the microtasks of Node.js do before the next read.
            if !self.open.exchanges.is_empty() {
                crate::tasks::next_turn().await;
            }
            if let Some(end) = self.send_replies() {
                return end;
            }
            let deadline = self.deadline();
            let can_read = self.can_read();
            let is_idle = self.message_start.is_none() && self.open.exchanges.is_empty();
            let has_output = self.out.needs_flush;
            let end = tokio::select! {
                biased;
                () = shared.cut.wait() => Some(self.cut()),
                () = stopping.wait(), if is_idle => Some(End::Cut),
                result = self.out.write_to(&mut self.writer), if has_output => {
                    self.idle_since = self.idle_since.map(|_| Instant::now());
                    result.is_err().then_some(End::Cut)
                }
                count = reader.read(&mut buffer), if can_read => match count {
                    Ok(0) => Some(self.client_ended()),
                    // TLS that ends with no notice.
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Some(self.client_ended()),
                    // A client that sends without a pause must also meet the time limit.
                    Ok(count) => self.received(&buffer[..count]).await.or_else(|| {
                        self.deadline().filter(|(at, _)| *at <= Instant::now()).map(|(_, end)| end)
                    }),
                    Err(_) => Some(End::Cut),
                },
                () = shared.changed.notified() => None,
                () = expired(deadline) => deadline.map(|(_, end)| end),
            };
            if let Some(end) = end {
                return end;
            }
        }
    }

    /// The next time limit, and how the connection then ends.
    fn deadline(&self) -> Option<(Instant, End)> {
        let ServerSettings { head_limit, request_limit, idle_limit, .. } = self.settings;
        let limit = if self.head_done { request_limit } else { head_limit.min(request_limit) };
        let message = self.message_start.map(|start| (start + limit, TIMEOUT));
        let idle = self.idle_since.map(|since| (since + idle_limit, End::Cut));
        [message, idle].into_iter().flatten().min_by_key(|(at, _)| *at)
    }

    /// A handler that does not read, or a client that sends more requests and does not read the replies, stops the reading.
    fn can_read(&self) -> bool {
        let waiting = self.out.size + self.open.shared.waiting.get();
        !self.open.incoming.is_full() && (self.open.exchanges.len() < 2 || waiting < HIGH_WATER_MARK)
    }

    fn has_started_reply(&self) -> bool {
        self.open
            .exchanges
            .front()
            .is_some_and(|first| matches!(&first.reply, Answer::Started(reply) if reply.is_head_sent()))
    }

    async fn received(&mut self, input: &[u8]) -> Option<End> {
        self.idle_since = self.idle_since.map(|_| Instant::now());
        let mut at = 0;
        self.has_written = false;
        // After the last reply, Node.js still gives the other requests of the packet to the handler.
        let mut ending = None;
        loop {
            match self.parser.next(input, &mut at) {
                Ok(None) => return ending,
                Err(_) if self.is_secure && self.has_written => return ending.or(Some(End::Cut)),
                Err(error) => return ending.or(Some(refusal(error))),
                Ok(Some(Event::Begin)) => {
                    self.message_start = Some(Instant::now());
                    self.head_done = false;
                }
                Ok(Some(Event::Head(head))) => {
                    self.head_done = true;
                    self.idle_since = None;
                    if let Some(end) = self.start(head) {
                        return ending.or(Some(end));
                    }
                    if ending.is_some() {
                        continue;
                    }
                    // A handler with a reply at once has written it before Node.js reads on. The parts of a stream wait in the socket until
                    // the packet is read (`cork`).
                    match self.write_reply(HIGH_WATER_MARK) {
                        Some(Written::Cut) => return Some(End::Cut),
                        Some(Written::All) => self.write_now(),
                        _ => {}
                    }
                }
                Ok(Some(event @ (Event::Body(_) | Event::Turn))) => {
                    if let Event::Body(part) = event {
                        self.open.incoming.push(&input[part]);
                    }
                    if ending.is_none() {
                        ending = self.take_turn().await;
                        self.is_ending = ending.is_some();
                    }
                    if ending == Some(End::Cut) {
                        return ending;
                    }
                }
                Ok(Some(Event::End)) => {
                    self.message_start = None;
                    self.open.incoming.end(Ok(()));
                }
            }
        }
    }

    /// After each part of a body and at `Event::Turn`, also inside a packet, Node.js runs what waits: the handlers go on, and the replies go
    /// out. It does not do so after a head or at the end of a message.
    async fn take_turn(&mut self) -> Option<End> {
        crate::tasks::next_turn().await;
        if self.open.shared.cut.is_set() {
            return Some(self.cut());
        }
        if !self.is_secure {
            return self.send_replies();
        }
        // In TLS a reply is complete only after the packet, so the next one still waits.
        let written = self.write_reply(HIGH_WATER_MARK);
        self.write_now();
        (written == Some(Written::Cut)).then_some(End::Cut)
    }

    /// `parserOnIncoming`: the checks before the handler, and then the handler in its own task, so that a client that leaves does not
    /// stop it.
    fn start(&mut self, head: Head) -> Option<End> {
        if head.method == "CONNECT" {
            return Some(End::Cut);
        }
        let headers = Headers(head.headers);
        let head = Head { headers: Vec::new(), ..head };
        let asked = Asked::new(&head, &headers);
        self.open.incoming = Rc::default();
        let (sender, receiver) = oneshot::channel();
        let response = Response { reply: Some(sender), shared: self.open.shared.clone() };
        let mut before: &[u8] = b"";
        let mut refused = None;
        if head.version == (1, 1) {
            let expect = headers.get("expect");
            if headers.get("host").is_none() {
                refused = Some(Reply::new(400).header("connection", "close"));
            } else if expect.as_ref().is_some_and(|value| has_word(value, "100-continue")) {
                before = b"HTTP/1.1 100 Continue\r\n\r\n";
            } else if expect.is_some() {
                refused = Some(Reply::new(417));
            }
        }
        let length = headers.get("content-length").and_then(|length| length.parse::<u64>().ok()).unwrap_or(0);
        self.open.exchanges.push_back(Exchange {
            asked,
            incoming: self.open.incoming.clone(),
            before,
            reply: Answer::Expected(receiver),
        });
        // The connection has it before the handler runs.
        if !self.is_ending && self.open.exchanges.len() == 1 {
            self.out.push(std::mem::take(&mut self.open.exchanges[0].before).into());
            self.write_now();
        }
        let has_limit = !matches!(&*head.method, "GET" | "HEAD" | "TRACE");
        let is_too_long = self.settings.max_declared_body.is_some_and(|limit| has_limit && length > limit);
        if is_too_long && refused.is_none() {
            return Some(TOO_LARGE);
        }
        let body = RequestBody { incoming: self.open.incoming.clone(), shared: self.open.shared.clone() };
        if let Some(reply) = refused {
            response.send(reply);
            return None;
        }
        let peer = self.peer.clone();
        let mut work = (self.handler)(
            Request { method: head.method, target: latin1(&head.target), peer, body, headers },
            response,
        );
        // The first part of a handler runs before Node.js reads on.
        if work.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending() {
            tokio::task::spawn_local(work);
        }
        None
    }

    /// Moves what is ready of the first reply to `out`. `None` when there is no reply.
    fn write_reply(&mut self, limit: usize) -> Option<Written> {
        let first = self.open.exchanges.front_mut()?;
        let before = std::mem::take(&mut first.before);
        if let Answer::Expected(receiver) = &mut first.reply {
            match receiver.try_recv() {
                Ok((reply, done)) => {
                    self.open.shared.waiting.update(|waiting| waiting - reply.size());
                    let seconds = self.settings.keep_alive_seconds;
                    let mut reply = Outgoing::new(reply, done, first.asked, seconds);
                    reply.add_continue(before);
                    first.reply = Answer::Started(reply);
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    self.out.push(before.into());
                    return Some(Written::Part);
                }
                Err(oneshot::error::TryRecvError::Closed) => return Some(Written::Cut),
            }
        }
        match &mut first.reply {
            Answer::Started(reply) => Some(reply.write(&mut self.out, limit)),
            Answer::Expected(_) => None,
        }
    }

    /// Writes in the middle of a packet.
    fn write_now(&mut self) {
        if self.out.needs_flush && !(self.is_secure && self.has_written) {
            self.try_flush();
            self.has_written = true;
        }
    }

    /// Writes what the socket takes at once.
    fn try_flush(&mut self) {
        let mut context = Context::from_waker(Waker::noop());
        // An error comes again at the next write.
        let _ = pin!(self.out.write_to(&mut self.writer)).poll(&mut context);
    }

    /// Sends the replies that are ready, until the socket takes no more.
    fn send_replies(&mut self) -> Option<End> {
        loop {
            let written = self.write_reply(HIGH_WATER_MARK)?;
            self.try_flush();
            if self.out.needs_flush {
                return None;
            }
            match written {
                Written::Part => return None,
                // The system took all of it, and nothing wakes the connection for the rest.
                Written::Full => continue,
                Written::Cut => return Some(End::Cut),
                Written::All => {}
            }
            // `resOnFinish`
            let Some(Exchange { reply: Answer::Started(reply), incoming, .. }) = self.open.exchanges.pop_front() else {
                return None;
            };
            reply.done.set();
            if !incoming.consumed.get() {
                incoming.drop_parts();
            }
            if reply.is_last {
                return Some(End::Shut);
            }
            if self.open.exchanges.is_empty() {
                self.idle_since = Some(Instant::now());
            }
        }
    }

    /// `socket.destroy()` of a server that ends all its connections. Node.js has written each reply in the step that made it; here the ones of the last
    /// step still wait for this task.
    fn cut(&mut self) -> End {
        self.send_replies();
        End::Cut
    }

    /// `socketOnEnd`: what is written goes out, and nothing more.
    fn client_ended(&mut self) -> End {
        if let Err(error) = self.parser.finish() {
            return refusal(error);
        }
        self.write_reply(usize::MAX);
        End::Shut
    }
}

async fn expired(deadline: Option<(Instant, End)>) {
    match deadline {
        Some((at, _)) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
