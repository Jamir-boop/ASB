//! A listener and its connections. hyper reads the requests and writes the replies; the time limits and the end of a connection are here.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use hyper::Version;
use hyper::body::Incoming;
use hyper::header::{HOST, HeaderMap};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, oneshot};
use tokio::task::AbortHandle;
use tokio::time::Instant;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;

use super::flag::Flag;
use super::message::{Peer, Reply, ReplyBody, Request, RequestBody, Response, header_text};

const HANDSHAKE_LIMIT: Duration = Duration::from_secs(120);
/// The largest target and headers of a request.
const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 1000;
/// How long a connection that ends still reads the rest of a body. A close with unread data resets the connection, and the client can then lose
/// the reply.
const LINGER: Duration = Duration::from_secs(1);

/// The time limits of the connections of one server. At a limit, the connection ends with no reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerSettings {
    /// From the first byte of a request to the end of its head; for the first request from the start of the connection.
    pub head_limit: Duration,
    /// From the first byte of a request to the end of its body. It never ends a slow reply.
    pub request_limit: Duration,
    /// How long a connection stays open after a reply until the first byte of the next request.
    pub idle_limit: Duration,
}

impl ServerSettings {
    pub const LOOPBACK: Self = Self {
        head_limit: Duration::from_secs(60),
        request_limit: Duration::from_secs(300),
        idle_limit: Duration::from_secs(6),
    };

    pub const CONNECTOR: Self =
        Self { head_limit: Duration::from_secs(10), request_limit: Duration::from_secs(30), ..Self::LOOPBACK };

    /// The request limit is longer than the one for a JSON body, because a file upload gets 60 s. The app tries only a GET again that
    /// fails on a kept connection, so it must drop idle connections first.
    pub const GATEWAY: Self = Self {
        head_limit: Duration::from_secs(10),
        request_limit: Duration::from_secs(75),
        idle_limit: Duration::from_secs(66),
    };
}

type Handler = Rc<dyn Fn(Request, Response) -> Pin<Box<dyn Future<Output = ()>>>>;

/// A server that listens. It stops when `close` runs, or when this value goes away.
pub struct Server {
    address: SocketAddr,
    listener: AbortHandle,
    connections: Rc<Connections>,
}

#[derive(Default)]
struct Connections {
    open: RefCell<HashMap<u64, Rc<Shared>>>,
    last_id: Cell<u64>,
    stopping: Rc<Flag>,
    none_left: Flag,
}

/// Takes its connection off the list, also when the task is stopped.
struct Listed {
    id: u64,
    connections: Rc<Connections>,
    shared: Rc<Shared>,
}

impl Drop for Listed {
    fn drop(&mut self) {
        self.shared.closed.set();
        let mut open = self.connections.open.borrow_mut();
        open.remove(&self.id);
        if open.is_empty() {
            self.connections.none_left.set();
        }
    }
}

impl Server {
    /// It needs a `LocalSet`. Each request runs `handler` in its own task.
    pub async fn listen<F, R>(
        address: SocketAddr,
        settings: ServerSettings,
        tls: Option<Arc<ServerConfig>>,
        handler: F,
    ) -> io::Result<Self>
    where
        F: Fn(Request, Response) -> R + 'static,
        R: Future<Output = ()> + 'static,
    {
        let listener = Listening(TcpListener::bind(address).await?);
        let address = listener.0.local_addr()?;
        let handler: Handler = Rc::new(move |request, response| Box::pin(handler(request, response)));
        let connections = Rc::new(Connections::default());
        connections.none_left.set();
        let accepted = connections.clone();
        let task = tokio::task::spawn_local(async move {
            loop {
                match listener.0.accept().await {
                    Ok((stream, address)) => accepted.start(stream, address, settings, tls.clone(), handler.clone()),
                    // For example too many open files: the next try must not come at once.
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        });
        Ok(Self { address, listener: task.abort_handle(), connections })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Ends each connection with its requests, also in a TLS handshake. The handlers go on, and what they give from now on goes nowhere. At its next
    /// turn, each connection first writes the replies that its handlers have given already, as much as the socket takes at once; `close` waits for this.
    pub fn close_all_connections(&self) {
        for connection in self.connections.open.borrow().values() {
            connection.cut.set();
        }
    }

    /// Takes no new connections, ends those with no request, and waits for the others.
    pub async fn close(&self) {
        self.listener.abort();
        self.connections.stopping.set();
        self.connections.none_left.wait().await;
        // The task has the socket until it ends.
        while !self.listener.is_finished() {
            tokio::task::yield_now().await;
        }
    }
}

/// The socket that takes the connections.
struct Listening(TcpListener);

#[cfg(unix)]
impl Drop for Listening {
    /// A program that starts on another thread has a copy of the socket until its `exec`, which would take connections and keep the port. `shutdown`
    /// ends the socket for each copy on Linux. Another system refuses it: then the wait leaves only the last moment of the `exec`. In Node.js, a start
    /// stops the whole program until the `exec`.
    fn drop(&mut self) {
        if rustix::net::shutdown(&self.0, rustix::net::Shutdown::Both).is_err() {
            asb_core::process::wait_for_starts();
        }
    }
}

impl Drop for Server {
    /// Nothing waits here: the connections write what is ready and end at their next turn, and with no later turn of the `LocalSet` they only end.
    fn drop(&mut self) {
        self.listener.abort();
        self.close_all_connections();
    }
}

impl Connections {
    fn start(
        self: &Rc<Self>,
        stream: TcpStream,
        address: SocketAddr,
        settings: ServerSettings,
        tls: Option<Arc<ServerConfig>>,
        handler: Handler,
    ) {
        let id = self.last_id.get() + 1;
        self.last_id.set(id);
        self.none_left.clear();
        let shared = Rc::new(Shared::new(settings));
        self.open.borrow_mut().insert(id, shared.clone());
        let listed = Listed { id, connections: self.clone(), shared: shared.clone() };
        let stopping = self.stopping.clone();
        tokio::task::spawn_local(async move {
            let _listed = listed;
            let _ = stream.set_nodelay(true);
            let Some(tls) = tls else {
                return serve(stream, Peer { address, certificate: None }, handler, &stopping, shared).await;
            };
            let handshake = tokio::time::timeout(HANDSHAKE_LIMIT, TlsAcceptor::from(tls).accept(stream));
            let accepted = tokio::select! {
                biased;
                () = shared.cut.wait() => return,
                accepted = handshake => accepted,
            };
            let Ok(Ok(stream)) = accepted else { return };
            let certificate =
                stream.get_ref().1.peer_certificates().and_then(|chain| chain.first()).map(|first| first.to_vec());
            serve(stream, Peer { address, certificate }, handler, &stopping, shared).await;
        });
    }
}

/// What a connection shares with its handlers, and the clock of its time limits.
pub(super) struct Shared {
    settings: ServerSettings,
    /// The client left, or the connection ended.
    pub closed: Flag,
    /// The server ended all its connections: what a handler gives from now on goes nowhere.
    pub cut: Flag,
    /// The end of the time limit that runs now. `changed` tells the task of the connection.
    limit: Cell<Option<Instant>>,
    pub changed: Notify,
    /// The first byte of the request that is not complete; `None` between two requests.
    start: Cell<Option<Instant>>,
    /// The number of the last request.
    number: Cell<u64>,
    has_open_body: Cell<bool>,
    has_open_reply: Cell<bool>,
    /// The connection ends after the reply to this request.
    is_last: Cell<bool>,
    pub last_reply_sent: Flag,
    /// The mark of a reply that hyper has whole and that waits for the end of the next flush.
    pub unflushed: Cell<Option<Rc<Flag>>>,
}

impl Shared {
    fn new(settings: ServerSettings) -> Self {
        Self {
            settings,
            closed: Flag::default(),
            cut: Flag::default(),
            limit: Cell::default(),
            changed: Notify::new(),
            start: Cell::default(),
            number: Cell::default(),
            has_open_body: Cell::default(),
            has_open_reply: Cell::default(),
            is_last: Cell::default(),
            last_reply_sent: Flag::default(),
            unflushed: Cell::default(),
        }
    }

    fn set_limit(&self, limit: Option<Instant>) {
        self.limit.set(limit);
        self.changed.notify_one();
    }

    /// The connection is open, or a byte came. Only the first byte after an idle time starts the limit of a head.
    fn byte_came(&self) {
        if self.start.get().is_none() {
            let now = Instant::now();
            self.start.set(Some(now));
            self.set_limit(Some(now + self.settings.head_limit));
        }
    }

    /// The head of a request is complete. Gives the number of the request for `body_ended`.
    pub fn request_started(&self, has_body: bool) -> u64 {
        // The request can have come together with the one before it.
        let start = self.start.get().unwrap_or_else(Instant::now);
        self.start.set(Some(start));
        self.number.update(|number| number + 1);
        self.has_open_body.set(has_body);
        self.has_open_reply.set(true);
        self.set_limit(has_body.then(|| start + self.settings.request_limit));
        self.number.get()
    }

    pub fn body_ended(&self, number: u64) {
        // The next request can come before the task of this body runs.
        if number == self.number.get() {
            self.has_open_body.set(false);
            self.part_ended();
        }
    }

    /// hyper flushes only when its buffer is empty.
    fn flushed(&self) {
        if let Some(done) = self.unflushed.take() {
            done.set();
            self.has_open_reply.set(false);
            if self.is_last.get() {
                self.last_reply_sent.set();
            }
            self.part_ended();
        }
    }

    fn part_ended(&self) {
        match (self.has_open_body.get(), self.has_open_reply.get()) {
            (false, false) => {
                self.start.set(None);
                self.set_limit(Some(Instant::now() + self.settings.idle_limit));
            }
            (false, true) => self.set_limit(None),
            (true, _) => {}
        }
    }
}

/// Serves the requests of one connection until its end. `stopping` is set when the server takes no new requests.
async fn serve<S>(stream: S, peer: Peer, handler: Handler, stopping: &Flag, shared: Rc<Shared>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    shared.byte_came();
    let (peer, own) = (Rc::new(peer), shared.clone());
    let closes = |headers: &HeaderMap| {
        header_text(headers, "connection").is_some_and(|value| value.to_ascii_lowercase().contains("close"))
    };
    let service = service_fn(move |request: hyper::Request<Incoming>| {
        let (head, body) = request.into_parts();
        own.is_last.set(head.version == Version::HTTP_10 || closes(&head.headers));
        let (sender, receiver) = oneshot::channel();
        let body = RequestBody::new(body, own.clone());
        let response = Response { reply: sender, shared: own.clone() };
        if head.version == Version::HTTP_11 && !head.headers.contains_key(HOST) {
            response.send(Reply::new(400).header("connection", "close"));
        } else if !own.cut.is_set() {
            let (method, target) = (head.method.to_string(), head.uri.to_string());
            let request = Request { method, target, peer: peer.clone(), body, headers: head.headers };
            // hyper drops this service when the client leaves, and the handler still runs to its end.
            tokio::task::spawn_local(handler(request, response));
        }
        let shared = own.clone();
        async move {
            // hyper ends the connection for this error: the handler gave no reply.
            let (Reply(reply), done) = receiver.await?;
            shared.is_last.set(shared.is_last.get() || closes(reply.headers()));
            Ok::<_, oneshot::error::RecvError>(reply.map(|content| ReplyBody { content, done, shared }))
        }
    });
    let mut builder = http1::Builder::new();
    // The timer of hyper also counts the idle time.
    builder.max_header_size(MAX_HEAD_BYTES).max_headers(MAX_HEADERS).header_read_timeout(None);
    let stream = TokioIo::new(Timed { stream, shared: shared.clone(), is_shut: false });
    let mut connection = pin!(builder.serve_connection(stream, service));
    let mut is_stopping = false;
    loop {
        let limit = shared.limit.get();
        tokio::select! {
            biased;
            () = shared.cut.wait() => {
                // The replies that the handlers gave before the cut still go out, as much as the socket takes at once.
                let _ = connection.as_mut().poll(&mut Context::from_waker(Waker::noop()));
                return;
            }
            // Before the connection: a client that sends without a pause must also meet its limit.
            () = tokio::time::sleep_until(limit.unwrap_or_else(Instant::now)), if limit.is_some() => {
                if shared.limit.get() == limit {
                    return;
                }
            }
            () = stopping.wait(), if !is_stopping => {
                is_stopping = true;
                connection.as_mut().graceful_shutdown();
            }
            _ = connection.as_mut() => return,
            () = shared.closed.wait() => return,
            () = shared.changed.notified() => {}
        }
    }
}

/// The stream of a connection, which tells the clock of its bytes.
struct Timed<S> {
    stream: S,
    shared: Rc<Shared>,
    is_shut: bool,
}

impl<S: AsyncRead + Unpin> AsyncRead for Timed<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        ready!(Pin::new(&mut self.stream).poll_read(context, buffer))?;
        if buffer.filled().len() > before {
            self.shared.byte_came();
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for Timed<S> {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, bytes)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(context, parts)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.stream).poll_flush(context))?;
        self.shared.flushed();
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.is_shut {
            ready!(Pin::new(&mut self.stream).poll_shutdown(context))?;
            self.is_shut = true;
            self.shared.set_limit(Some(Instant::now() + LINGER));
        }
        let mut rest = [0; 16 * 1024];
        while self.shared.has_open_body.get() {
            let mut buffer = ReadBuf::new(&mut rest);
            ready!(Pin::new(&mut self.stream).poll_read(context, &mut buffer))?;
            if buffer.filled().is_empty() {
                break;
            }
        }
        Poll::Ready(Ok(()))
    }
}
