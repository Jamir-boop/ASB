//! A listener and its connections: `http.createServer` and `https.createServer`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::AbortHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::server::TlsStream;

use super::connection;
use super::flag::Flag;
use super::message::{Peer, Request, Response, Shared};

/// `handshakeTimeout` of the TLS server of Node.js.
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(120);

/// The limits of one server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerSettings {
    /// `headersTimeout`: from the first byte of a request to the end of its head; for the first request from the start of the connection.
    pub head_limit: Duration,
    /// `requestTimeout`: from the first byte of a request to the end of its body. It never ends a slow reply.
    pub request_limit: Duration,
    /// How long a connection stays open with no byte from the client after a reply.
    pub idle_limit: Duration,
    /// The seconds in `Keep-Alive: timeout=`; `None` sends neither this header nor `Connection: keep-alive`.
    pub keep_alive_seconds: Option<u64>,
    /// The largest target and headers of a request, and the largest trailers of a chunked body.
    pub max_head_bytes: usize,
    /// A request with more headers gets a 431.
    pub max_headers: usize,
    /// A longer `Content-Length` gets a 413 before the handler, but not for GET, HEAD, and TRACE. Node.js has no such rule; the relay
    /// has it from Bun.
    pub max_declared_body: Option<u64>,
}

impl ServerSettings {
    /// The defaults of Node.js 24, as the loopback server has them.
    pub const LOOPBACK: Self = Self {
        head_limit: Duration::from_secs(60),
        request_limit: Duration::from_secs(300),
        // Node.js adds one second to `keepAliveTimeout`.
        idle_limit: Duration::from_secs(6),
        keep_alive_seconds: Some(5),
        max_head_bytes: 16 * 1024,
        max_headers: 1000,
        max_declared_body: None,
    };

    pub const CONNECTOR: Self =
        Self { head_limit: Duration::from_secs(10), request_limit: Duration::from_secs(30), ..Self::LOOPBACK };

    /// The request limit is longer than the one for a JSON body, because a file upload gets 60 s. The app tries only a GET again that
    /// fails on a kept connection, so it must drop idle connections first.
    pub const GATEWAY: Self = Self {
        head_limit: Duration::from_secs(10),
        request_limit: Duration::from_secs(75),
        idle_limit: Duration::from_secs(66),
        keep_alive_seconds: Some(65),
        ..Self::LOOPBACK
    };
}

pub(super) type Handler = Rc<dyn Fn(Request, Response) -> Pin<Box<dyn Future<Output = ()>>>>;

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
}

impl Drop for Listed {
    fn drop(&mut self) {
        let mut open = self.connections.open.borrow_mut();
        open.remove(&self.id);
        if open.is_empty() {
            self.connections.none_left.set();
        }
    }
}

impl Server {
    /// `server.listen(port, address)`. It needs a `LocalSet`. Each request runs `handler` in its own task.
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

    /// `server.close(callback)`: takes no new connections, ends those with no request, and waits for the others.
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
        let listed = Listed { id, connections: self.clone() };
        let shared = Rc::<Shared>::default();
        self.open.borrow_mut().insert(id, shared.clone());
        let (stopping, own) = (self.stopping.clone(), shared.clone());
        let work = async move {
            let _ = stream.set_nodelay(true);
            let Some(tls) = tls else {
                let peer = Peer { address, certificate: None };
                connection::serve(stream, false, peer, settings, handler, stopping, own).await;
                return;
            };
            let Ok(Some(stream)) = tokio::time::timeout(HANDSHAKE_LIMIT, handshake(stream, tls)).await else { return };
            let certificate =
                stream.get_ref().1.peer_certificates().and_then(|chain| chain.first()).map(|first| first.to_vec());
            connection::serve(stream, true, Peer { address, certificate }, settings, handler, stopping, own).await;
        };
        tokio::task::spawn_local(async move {
            let _listed = listed;
            tokio::select! {
                biased;
                () = work => {}
                // The handshake and the end of a connection have no reply to write.
                () = shared.cut.wait() => {}
            }
        });
    }
}

/// What a server does with the first bytes of a client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum First {
    /// The first record is not complete.
    Part,
    /// No message: OpenSSL waits for the next one.
    Empty,
    Hello,
    NoTls,
    /// The low byte of the version of the record, and the alert.
    Refused(u8, u8),
}

fn first_record(input: &[u8]) -> First {
    const LARGEST_RECORD: usize = 16 * 1024;
    const LARGEST_HELLO: usize = 131_396;
    const CHANGE_CIPHER_SPEC: u8 = 20;
    const HANDSHAKE: u8 = 22;
    const CLIENT_HELLO: u8 = 1;
    const UNEXPECTED_MESSAGE: u8 = 10;
    const RECORD_OVERFLOW: u8 = 22;
    const ILLEGAL_PARAMETER: u8 = 47;
    const DECODE_ERROR: u8 = 50;
    const PROTOCOL_VERSION: u8 = 70;
    let &[kind, major, minor, high, low, ref body @ ..] = input else { return First::Part };
    let length = usize::from(u16::from_be_bytes([high, low]));
    if kind >= 0x80 && minor == CLIENT_HELLO {
        // SSL 2.0: two bytes of length, and the message. The shortest one has 9 bytes.
        return First::Refused(3, if kind == 0x80 && major < 9 { DECODE_ERROR } else { PROTOCOL_VERSION });
    }
    if major != 3 {
        return First::NoTls;
    }
    if length > LARGEST_RECORD {
        return First::Refused(3, RECORD_OVERFLOW);
    }
    let Some(body) = body.get(..length) else { return First::Part };
    match (kind, body) {
        (CHANGE_CIPHER_SPEC | HANDSHAKE, []) => First::Empty,
        (CHANGE_CIPHER_SPEC, _) => First::Refused(3, UNEXPECTED_MESSAGE),
        (HANDSHAKE, &[CLIENT_HELLO, a, b, c, ..]) if u32::from_be_bytes([0, a, b, c]) as usize > LARGEST_HELLO => {
            First::Refused(3, ILLEGAL_PARAMETER)
        }
        (HANDSHAKE, [CLIENT_HELLO, ..]) => First::Hello,
        // The type of a message counts when all of its head is here.
        (HANDSHAKE, _) if length >= 4 => First::Refused(3, UNEXPECTED_MESSAGE),
        (HANDSHAKE, _) => First::Hello,
        _ => First::Refused(if minor == 4 { 3 } else { minor }, UNEXPECTED_MESSAGE),
    }
}

/// The start of a TLS connection. OpenSSL ends a connection with no TLS with no alert, and has other alerts for a first record that is no
/// `ClientHello`, so this looks at that record before the crate gets it.
async fn handshake(
    stream: TcpStream,
    tls: Arc<ServerConfig>,
) -> Option<TlsStream<impl AsyncRead + AsyncWrite + Unpin>> {
    let (mut reader, mut writer) = stream.into_split();
    let mut input = Vec::with_capacity(64 * 1024);
    loop {
        match first_record(&input) {
            First::Part => {
                if reader.read_buf(&mut input).await.ok()? == 0 {
                    return None;
                }
            }
            First::Empty => drop(input.drain(..5)),
            First::Hello => break,
            First::NoTls => {
                connection::linger(tokio::io::join(reader, writer)).await;
                return None;
            }
            First::Refused(version, alert) => {
                writer.write_all(&[21, 3, version, 0, 2, 2, alert]).await.ok()?;
                connection::linger(tokio::io::join(reader, writer)).await;
                return None;
            }
        }
    }
    let stream = tokio::io::join(io::Cursor::new(input).chain(reader), writer);
    TlsAcceptor::from(tls).accept(stream).await.ok()
}
