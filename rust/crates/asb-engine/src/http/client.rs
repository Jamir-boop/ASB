//! `http.request` and `https.request`: which failure came before the request went out, time limits, and kept connections of members.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::io::{self, Read};
use std::net::{IpAddr, SocketAddr};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::node_url::NodeUrl;
use asb_core::process;
use asb_core::runtime_text::{call_message, connect_at_once_message, connect_message, connect_without_socket_message};
use asb_core::uri::decode_component;
use flate2::bufread::{DeflateDecoder, GzDecoder, ZlibDecoder};
use hyper::body::Bytes;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf, ReadHalf, WriteHalf};
use tokio::net::{TcpSocket, TcpStream};
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;
use url::Url;

use super::flag::Flag;
use super::lookup::look_up;
use super::message::{Headers, Output, header_bytes};
use super::parser::{Event, Kind, Parser};
use super::tls::{TlsFault, WebClient, fingerprint};

/// `error.code` and `error.message` of Node.js. ASB's own codes are `timeout`, `too-large`, and `pin-mismatch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientError {
    pub code: String,
    pub message: String,
    /// The request went to the connection, so the server can have it.
    pub handed_off: bool,
}

impl ClientError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), handed_off: false }
    }

    /// An error of ASB whose text is its code.
    fn own(code: &str) -> Self {
        Self::new(code, code)
    }

    fn system(call: &str, error: &io::Error) -> Self {
        Self::new(&process::error_code(error), call_message(error, call))
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ClientError {}

#[derive(Clone, Debug)]
pub enum Security {
    /// `http:`
    Plain,
    /// The request goes out only when the certificate of the server has this fingerprint. `config` is a `tls::pinned_client`.
    Pinned { config: Arc<ClientConfig>, fingerprint: String },
    /// The usual check; `config` is a `tls::web_client`.
    Web(Arc<WebClient>),
}

/// Where a request goes.
#[derive(Clone, Debug)]
pub struct Target {
    /// A host name, or an IP address with no brackets.
    pub host: String,
    /// Above 65535 it gives an error, as in Node.js.
    pub port: u32,
    pub security: Security,
}

impl Target {
    /// The engine, the relay, and the connector.
    pub fn loopback(port: u16) -> Self {
        Self { host: "127.0.0.1".into(), port: port.into(), security: Security::Plain }
    }

    /// `https.request(url)` for an `http:` or `https:` URL, with the path of its request.
    pub fn of_url(url: &str, web: &Arc<WebClient>) -> Option<(Self, String)> {
        let found = NodeUrl::parse(url, None).filter(|found| !found.is_file)?;
        // Node.js decodes the user and the password, and throws for a wrong escape.
        decode_component(found.url.username())?;
        decode_component(found.url.password().unwrap_or_default())?;
        let (target, mut path) = Self::of(&found.url, web)?;
        // `url.search` has no question mark for an empty query.
        if found.url.query() == Some("") {
            path.pop();
        }
        Some((Self { host: found.text(&target.host), ..target }, found.text(&path)))
    }

    fn of(url: &Url, web: &Arc<WebClient>) -> Option<(Self, String)> {
        let (security, usual_port) = match url.scheme() {
            "http" => (Security::Plain, 80),
            "https" => (Security::Web(web.clone()), 443),
            _ => return None,
        };
        // Port 0 is no port in Node.js.
        let port = url.port().filter(|port| *port != 0).unwrap_or(usual_port);
        let host = url.host_str()?.trim_matches(['[', ']']).to_owned();
        let path = url.query().map_or_else(|| url.path().to_owned(), |query| format!("{}?{query}", url.path()));
        Some((Self { host, port: port.into(), security }, path))
    }

    /// The `Host` header.
    fn name(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let usual = if matches!(self.security, Security::Plain) { 80 } else { 443 };
        if self.port == usual { host } else { format!("{host}:{}", self.port) }
    }
}

/// The time limits of one request. Each one gives an error with the code `timeout`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// From the start to the end of the reply.
    pub total: Option<Duration>,
    /// From the start until the request goes out.
    pub handoff: Option<Duration>,
    /// `request.setTimeout`: with no byte in either direction. It starts when the TCP connection is open.
    ///
    /// It ends only a step that runs: the request, or `chunk`. Nothing ends a reply that its caller does not read, and Node.js closes that connection
    /// too. So a caller that passes the body on to a slow reader needs its own timer.
    pub idle: Option<Duration>,
}

#[derive(Clone, Debug)]
pub struct Call {
    pub method: &'static str,
    /// The path with its query.
    pub path: String,
    /// They replace `host`, `connection`, and `content-length`. The names are in lower case.
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<Bytes>,
    pub limits: Limits,
}

struct Clock {
    limits: Limits,
    started: Instant,
    /// The last byte in either direction; `None` before the connection is open.
    activity: Rc<Cell<Option<Instant>>>,
    handed_off: Cell<bool>,
}

impl Clock {
    fn new(limits: Limits) -> Self {
        Self { limits, started: Instant::now(), activity: Rc::default(), handed_off: Cell::new(false) }
    }

    fn deadline(&self) -> Option<Instant> {
        let Limits { total, handoff, idle } = self.limits;
        let handoff = handoff.filter(|_| !self.handed_off.get());
        let from_start = [total, handoff].into_iter().flatten().map(|limit| self.started + limit);
        from_start.chain(self.activity.get().zip(idle).map(|(at, limit)| at + limit)).min()
    }

    /// Runs one step of the request until a time limit.
    async fn run<T>(&self, step: impl Future<Output = Result<T, ClientError>>) -> Result<T, ClientError> {
        let mut step = pin!(step);
        let result = loop {
            let deadline = self.deadline();
            let expired = async {
                match deadline {
                    // An idle limit can start while the step runs.
                    None if self.limits.idle.is_some() => tokio::time::sleep(Duration::from_millis(100)).await,
                    None => std::future::pending().await,
                    Some(at) => tokio::time::sleep_until(at).await,
                }
            };
            tokio::select! {
                biased;
                result = &mut step => break result,
                () = expired => if self.deadline().is_some_and(|at| at <= Instant::now()) {
                    break Err(ClientError::own("timeout"));
                }
            }
        };
        result.map_err(|error| ClientError { handed_off: self.handed_off.get(), ..error })
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin {}
impl<S: AsyncRead + AsyncWrite + Unpin> Stream for S {}

/// The connection of a TLS client, which looks at the first bytes of the server.
struct FirstBytes {
    stream: TcpStream,
    seen: Vec<u8>,
}

impl AsyncRead for FirstBytes {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        const SIZE: usize = 7;
        let start = buffer.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(context, buffer);
        if self.seen.len() < SIZE {
            self.seen.extend(&buffer.filled()[start..]);
            // An alert record with the warning "no renegotiation".
            if matches!(self.seen[..], [21, 3, _, 0, 2, 1, 100, ..]) {
                return Poll::Ready(Err(io::Error::other(TlsFault::NO_RENEGOTIATION)));
            }
        }
        result
    }
}

impl AsyncWrite for FirstBytes {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

/// A part of a reply.
#[derive(Debug)]
enum Part {
    Head { status: u16, headers: Headers },
    Body(Bytes),
    End,
}

/// An open connection with the state of one request. It closes when this value goes away.
struct Connection {
    reader: ReadHalf<Box<dyn Stream>>,
    writer: WriteHalf<Box<dyn Stream>>,
    out: Output,
    parser: Parser,
    /// What came and is not taken yet.
    parts: VecDeque<Part>,
    /// `req.res`: the head of the final reply came.
    has_head: bool,
    is_complete: bool,
    /// The reply lets the connection stay.
    stays: bool,
    failure: Option<ClientError>,
    activity: Rc<Cell<Option<Instant>>>,
    /// `socket.destroy()` from another place.
    cut: Rc<Flag>,
}

/// What a reply can have before its end.
const MAX_HEAD: usize = 16 * 1024;
/// Node.js drops the headers after these.
const MAX_HEADERS: usize = 1000;

impl Connection {
    async fn open(target: &Target, activity: &Rc<Cell<Option<Instant>>>) -> Result<Self, ClientError> {
        let Ok(port) = u16::try_from(target.port) else {
            let message = format!("Port should be >= 0 and < 65536. Received type number ({}).", target.port);
            return Err(ClientError::new("ERR_SOCKET_BAD_PORT", message));
        };
        let stream = connect(&target.host, port).await?;
        activity.set(Some(Instant::now()));
        let _ = stream.set_nodelay(true);
        let config = match &target.security {
            Security::Plain => return Ok(Self::start(Box::new(stream), activity)),
            Security::Pinned { config, .. } => config.clone(),
            Security::Web(web) => web.config.clone(),
        };
        let refused = |TlsFault { code, message }| ClientError::new(code, message);
        // rustls refuses some names that Node.js takes, for example `a-.test`.
        let name = ServerName::try_from(target.host.clone()).map_err(|_| refused(TlsFault::OTHER))?;
        let stream = FirstBytes { stream, seen: Vec::new() };
        let stream =
            TlsConnector::from(config).connect(name.clone(), stream).await.map_err(|error| {
                match TlsFault::of(&error) {
                    Some(fault) => refused(fault),
                    None if error.raw_os_error().is_some() => ClientError::system("read", &error),
                    None => ClientError::new(
                        "ECONNRESET",
                        "Client network socket disconnected before secure TLS connection was established",
                    ),
                }
            })?;
        let certificates = stream.get_ref().1.peer_certificates().unwrap_or_default();
        match &target.security {
            Security::Plain => {}
            Security::Pinned { fingerprint: pin, .. } => {
                if certificates.first().is_none_or(|certificate| fingerprint(certificate) != *pin) {
                    return Err(ClientError::own("pin-mismatch"));
                }
            }
            Security::Web(web) => web.check(certificates, &name).map_err(refused)?,
        }
        Ok(Self::start(Box::new(stream), activity))
    }

    fn start(stream: Box<dyn Stream>, activity: &Rc<Cell<Option<Instant>>>) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        Self {
            reader,
            writer,
            out: Output::default(),
            parser: Parser::new(Kind::Reply, MAX_HEAD, MAX_HEADERS),
            parts: VecDeque::new(),
            has_head: false,
            is_complete: false,
            stays: false,
            failure: None,
            activity: activity.clone(),
            cut: Rc::default(),
        }
    }

    /// Makes a kept connection ready for its next request.
    fn reset(&mut self, activity: &Rc<Cell<Option<Instant>>>) {
        self.activity = activity.clone();
        (self.has_head, self.is_complete, self.stays) = (false, false, false);
    }

    /// `false` when the server closed a free connection or sent something on it.
    fn is_open(&mut self) -> bool {
        let mut context = Context::from_waker(Waker::noop());
        !self.cut.is_set() && pin!(self.reader.read(&mut [0])).poll(&mut context).is_pending()
    }

    /// The next part of the reply. It also sends what is left of the request.
    async fn part(&mut self, is_head_request: bool) -> Result<Part, ClientError> {
        if let Some(part) = self.parts.pop_front() {
            return Ok(part);
        }
        let mut buffer = vec![0; 16 * 1024];
        loop {
            let has_output = self.out.needs_flush;
            let count = tokio::select! {
                biased;
                () = self.cut.wait() => return Err(self.stopped()),
                count = self.reader.read(&mut buffer) => count,
                result = self.out.write_to(&mut self.writer), if has_output => {
                    match result {
                        Ok(()) => self.activity.set(Some(Instant::now())),
                        // The server can have sent its reply before it closed the connection.
                        Err(error) => {
                            self.out = Output::default();
                            self.failure = Some(ClientError::system("write", &error));
                        }
                    }
                    continue;
                }
            };
            match count {
                Ok(count @ 1..) => {
                    self.activity.set(Some(Instant::now()));
                    self.received(&buffer[..count], is_head_request).await?;
                }
                // A server that closes TLS with no notice: Node.js takes it as the end.
                Ok(0) => self.ended()?,
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => self.ended()?,
                Err(error) => {
                    // An alert that comes after the handshake, for example for a client with no certificate.
                    if let Some(fault) = TlsFault::of(&error) {
                        return Err(ClientError::new(&fault.late_code(), fault.message));
                    }
                    return Err(self.failure.take().unwrap_or_else(|| ClientError::system("read", &error)));
                }
            }
            if let Some(part) = self.parts.pop_front() {
                return Ok(part);
            }
        }
    }

    /// `socketOnData`: an error comes before the parts of the same packet.
    async fn received(&mut self, input: &[u8], is_head_request: bool) -> Result<(), ClientError> {
        let mut at = 0;
        loop {
            let event = self
                .parser
                .next(input, &mut at)
                .map_err(|error| ClientError::new(error.code, format!("Parse Error: {}", error.reason)))?;
            match event {
                None => return Ok(()),
                // A second reply, which Node.js drops.
                Some(_) if self.is_complete => self.stays = false,
                Some(Event::Begin | Event::Turn) => {}
                Some(Event::Head(head)) => {
                    let is_final = head.status == 101 || !matches!(head.status, 100..=199);
                    self.parser.no_body = is_head_request || !is_final;
                    // Node.js closes the connection and says nothing: only a time limit ends the request.
                    if head.status == 101 && head.upgrade {
                        let _ = self.writer.shutdown().await;
                        return std::future::pending().await;
                    }
                    if is_final {
                        (self.has_head, self.stays) = (true, head.keep_alive);
                        self.parts.push_back(Part::Head { status: head.status, headers: Headers(head.headers) });
                    }
                }
                Some(Event::Body(part)) => self.parts.push_back(Part::Body(Bytes::copy_from_slice(&input[part]))),
                Some(Event::End) if !self.has_head => {}
                Some(Event::End) => {
                    self.is_complete = true;
                    self.parts.push_back(Part::End);
                }
            }
        }
    }

    /// `socketOnEnd`
    fn ended(&mut self) -> Result<(), ClientError> {
        self.stays = false;
        if self.has_head && matches!(self.parser.finish(), Ok(Some(Event::End))) {
            self.is_complete = true;
            self.parts.push_back(Part::End);
            return Ok(());
        }
        Err(self.stopped())
    }

    /// `socketCloseListener`
    fn stopped(&mut self) -> ClientError {
        let error = if self.has_head { ClientError::new("ECONNRESET", "aborted") } else { hang_up() };
        self.failure.take().unwrap_or(error)
    }
}

fn hang_up() -> ClientError {
    ClientError::new("ECONNRESET", "socket hang up")
}

/// Opens a TCP connection. The addresses of a name go one after the other, IPv4 and IPv6 in turn, and each one but the last gets
/// 250 ms, as in Node.js (`autoSelectFamily`).
async fn connect(host: &str, port: u16) -> Result<TcpStream, ClientError> {
    let addresses: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(address) => vec![(address, port).into()],
        Err(_) => {
            let found = look_up(host).await;
            let found = found.map_err(|code| ClientError::new(&code, format!("getaddrinfo {code} {host}")))?;
            in_turn(found.into_iter().map(|address| (address, port).into()).collect())
        }
    };
    // An IPv6 address can have a zone, which only the host has.
    let name = |ip: IpAddr| if host.contains(':') { format!("{host}:{port}") } else { format!("{ip}:{port}") };
    let mut errors = Vec::new();
    let mut fail = |error: &io::Error, text: String| errors.push(ClientError::new(&process::error_code(error), text));
    for (index, address) in addresses.iter().enumerate() {
        let ip = address.ip();
        let socket = match if address.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() } {
            Ok(socket) => socket,
            Err(error) => {
                fail(&error, connect_without_socket_message(&error, &name(ip)));
                continue;
            }
        };
        #[cfg(windows)]
        asb_core::loopback::refuse_at_once(&socket, ip);
        let mut attempt = pin!(socket.connect(*address));
        let at_once = attempt.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        let is_at_once = at_once.is_ready();
        let result = if let Poll::Ready(result) = at_once {
            result
        } else if index + 1 < addresses.len() {
            let limited = tokio::time::timeout(Duration::from_millis(250), attempt).await;
            limited.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        } else {
            attempt.await
        };
        match result {
            Ok(stream) => return Ok(stream),
            Err(error) if is_at_once => fail(&error, connect_at_once_message(&error, &name(ip), ip)),
            Err(error) => fail(&error, connect_message(&error, &name(ip))),
        }
    }
    let is_aggregate = errors.len() > 1;
    Err(match errors.into_iter().next() {
        None => ClientError::new("ENOTFOUND", format!("getaddrinfo ENOTFOUND {host}")),
        // The code of an `AggregateError` is the one of its first error, and it has no text.
        Some(first) if is_aggregate => ClientError { message: String::new(), ..first },
        Some(first) => first,
    })
}

/// The family of the first address, then the other one, and so on. Each address comes one time.
fn in_turn(found: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut families = [Vec::new(), Vec::new()];
    for address in &found {
        let list = &mut families[usize::from(address.is_ipv4() != found[0].is_ipv4())];
        if !list.contains(address) {
            list.push(*address);
        }
    }
    let longest = families[0].len().max(families[1].len());
    (0..longest).flat_map(|index| families.iter().filter_map(move |list| list.get(index).copied())).collect()
}

/// The head of a reply; its body comes in parts. The connection closes when this value goes away, also in the middle of the body.
pub struct IncomingReply {
    pub status: u16,
    headers: Headers,
    connection: Connection,
    clock: Clock,
}

impl fmt::Debug for IncomingReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("IncomingReply").field("status", &self.status).finish_non_exhaustive()
    }
}

impl IncomingReply {
    /// `reply.headers[name]`
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name)
    }

    /// `chunk` needs no wait: its part, or the end, came already.
    pub fn has_chunk(&self) -> bool {
        self.connection.is_complete || !self.connection.parts.is_empty()
    }

    /// The next part of the body, or `None` at its end.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, ClientError> {
        let Self { connection, clock, .. } = self;
        if connection.is_complete && connection.parts.is_empty() {
            return Ok(None);
        }
        clock
            .run(async {
                Ok(match connection.part(false).await? {
                    Part::Body(bytes) => Some(bytes),
                    Part::Head { .. } | Part::End => None,
                })
            })
            .await
    }

    /// The whole body; more than `limit` bytes give the error `too-large`.
    pub async fn bytes(&mut self, limit: usize) -> Result<Vec<u8>, ClientError> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            if bytes.len() + chunk.len() > limit {
                return Err(ClientError { handed_off: true, ..ClientError::own("too-large") });
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// The body with only the parts that fit in `limit` bytes; the others are read and go away.
    pub async fn first_bytes(&mut self, limit: usize) -> Result<Vec<u8>, ClientError> {
        let (mut bytes, mut size) = (Vec::new(), 0);
        while let Some(chunk) = self.chunk().await? {
            size += chunk.len();
            if size <= limit {
                bytes.extend_from_slice(&chunk);
            }
        }
        Ok(bytes)
    }
}

/// Sends one request on a new connection (`agent: false`), and gives the head of the reply. It needs a `LocalSet`.
pub async fn send(target: &Target, call: Call) -> Result<IncomingReply, ClientError> {
    let request = request(target, &call, false)?;
    let clock = Clock::new(call.limits);
    let connection = clock.run(Connection::open(target, &clock.activity)).await?;
    exchange(connection, request, call.method == "HEAD", clock).await
}

async fn exchange(
    mut connection: Connection,
    request: Vec<Bytes>,
    is_head_request: bool,
    clock: Clock,
) -> Result<IncomingReply, ClientError> {
    clock.handed_off.set(true);
    request.into_iter().for_each(|part| connection.out.push(part));
    let result = clock.run(async {
        match connection.part(is_head_request).await? {
            Part::Head { status, headers } => Ok((status, headers)),
            // The head always comes first.
            Part::Body(_) | Part::End => Err(hang_up()),
        }
    });
    let (status, headers) = result.await?;
    Ok(IncomingReply { status, headers, connection, clock })
}

/// The bytes of a request. Its errors come before the connection, as in Node.js.
fn request(target: &Target, call: &Call, keep: bool) -> Result<Vec<Bytes>, ClientError> {
    let path: Option<Vec<u8>> =
        call.path.chars().map(|letter| u8::try_from(letter).ok().filter(|byte| *byte > b' ')).collect();
    let path =
        path.ok_or_else(|| ClientError::new("ERR_UNESCAPED_CHARACTERS", "Request path contains unescaped characters"))?;
    let body = call.body.clone().unwrap_or_default();
    let mut lines: Vec<(&str, String)> = Vec::new();
    lines.extend(call.headers.iter().map(|(name, value)| (*name, value.clone())));
    let mut add = |name: &'static str, value: String| {
        if !call.headers.iter().any(|(given, _)| given.eq_ignore_ascii_case(name)) {
            lines.push((name, value));
        }
    };
    // An error text shows this name.
    add("Host", target.name());
    add("connection", if keep { "keep-alive" } else { "close" }.into());
    if !body.is_empty() || !matches!(call.method, "GET" | "HEAD" | "DELETE" | "OPTIONS" | "TRACE") {
        add("content-length", body.len().to_string());
    }
    let mut head = [call.method.as_bytes(), b" ", &path, b" HTTP/1.1\r\n"].concat();
    for (name, value) in lines {
        let value = header_bytes(&value).ok_or_else(|| {
            ClientError::new("ERR_INVALID_CHAR", format!("Invalid character in header content [\"{name}\"]"))
        })?;
        head.extend([name.as_bytes(), b": ", &value, b"\r\n"].concat());
    }
    head.extend(b"\r\n");
    Ok(vec![head.into(), body])
}

/// An address of a member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub kind: String,
    pub address: String,
}

/// The last address that worked first, then LAN, ZeroTier, and Tailscale.
pub fn address_order<'a>(addresses: &'a [Address], last_address: &str) -> Vec<&'a Address> {
    let mut sorted: Vec<&Address> = addresses.iter().collect();
    // Another kind comes first, as `indexOf` gives -1.
    let place = |kind: &str| ["lan", "zerotier", "tailscale"].iter().position(|item| *item == kind);
    sorted.sort_by_key(|item| (item.address != last_address, place(&item.kind)));
    sorted
}

/// A kept connection closes after 30 s with no traffic, before the 65 s of the gateway of a member.
const PEER_IDLE_SOCKET: Duration = Duration::from_secs(30);
const FREE_CONNECTIONS: usize = 2;

/// The kept connections of the GET requests to members. They belong to one own certificate; each address, port, and pin has its own.
#[derive(Clone, Default)]
pub struct KeptConnections(Rc<Pool>);

#[derive(Default)]
struct Pool {
    free: RefCell<HashMap<PoolKey, Vec<(u64, Connection)>>>,
    /// The connections with a request, by pin.
    busy: RefCell<Vec<(String, Rc<Flag>)>>,
    last_id: Cell<u64>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PoolKey {
    address: String,
    port: u32,
    pin: String,
}

impl KeptConnections {
    /// The free connection that came last and is still open.
    fn take(&self, key: &PoolKey) -> Option<Connection> {
        let mut free = self.0.free.borrow_mut();
        let list = free.get_mut(key)?;
        std::iter::from_fn(|| list.pop()).find_map(|(_, mut connection)| connection.is_open().then_some(connection))
    }

    fn mark_busy(&self, key: &PoolKey, cut: &Rc<Flag>) {
        let mut busy = self.0.busy.borrow_mut();
        // The others went away with an error.
        busy.retain(|(_, cut)| Rc::strong_count(cut) > 1);
        busy.push((key.pin.clone(), cut.clone()));
    }

    fn give_back(&self, key: PoolKey, mut connection: Connection) {
        self.0.busy.borrow_mut().retain(|(_, cut)| !Rc::ptr_eq(cut, &connection.cut));
        let id = self.0.last_id.get() + 1;
        let mut free = self.0.free.borrow_mut();
        let list = free.entry(key.clone()).or_default();
        list.retain_mut(|(_, connection)| connection.is_open());
        if !connection.is_open() || list.len() >= FREE_CONNECTIONS {
            return;
        }
        self.0.last_id.set(id);
        list.push((id, connection));
        let pool = Rc::downgrade(&self.0);
        tokio::task::spawn_local(async move {
            tokio::time::sleep(PEER_IDLE_SOCKET).await;
            // A connection that had another request since then has another ID.
            if let Some(pool) = pool.upgrade()
                && let Some(list) = pool.free.borrow_mut().get_mut(&key)
            {
                list.retain(|(item, _)| *item != id);
            }
        });
    }

    /// `closePeerAgents`: closes the connections of the member with this pin. The poller of a member calls it when it stops: the member
    /// left the group, or the engine stopped.
    pub fn close(&self, pin: &str) {
        self.0.free.borrow_mut().retain(|key, _| key.pin != pin);
        self.0.busy.borrow_mut().retain(|(item, cut)| {
            if item == pin {
                cut.set();
            }
            item != pin
        });
    }
}

/// `peerRequest(options)`
#[derive(Clone, Debug)]
pub struct MemberCall<'a> {
    pub addresses: &'a [Address],
    pub port: u32,
    pub fingerprint: &'a str,
    pub config: Arc<ClientConfig>,
    pub method: &'static str,
    pub path: &'a str,
    /// The body and its `content-type`.
    pub body: Option<(Bytes, &'static str)>,
    pub headers: Vec<(&'static str, String)>,
    /// Empty for no `if-none-match`.
    pub etag: &'a str,
    pub timeout: Duration,
    pub last_address: &'a str,
    /// The largest reply, also after gunzip.
    pub max_bytes: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClientReply {
    pub status: u16,
    /// Empty when there is none.
    pub etag: String,
    /// `null` for an empty body.
    pub body: Lossless,
    pub address: String,
}

/// Tries the member addresses in order, and gives the reply of the first address that answers.
///
/// A GET tries each address for the whole timeout. Other methods have one total timeout, and go to the next address only when the
/// request did not go out: an error with `handed_off` ends the attempt, so a member never gets the same POST twice. Before the handoff
/// each address of such a request gets an equal share of the time that is left, so one address that hangs does not use it all.
pub async fn request_member(kept: &KeptConnections, call: &MemberCall<'_>) -> Result<ClientReply, ClientError> {
    let started = Instant::now();
    let is_get = call.method == "GET";
    let mut failure = ClientError { code: String::new(), ..ClientError::own("no-address") };
    let addresses = address_order(call.addresses, call.last_address);
    for (index, address) in addresses.iter().enumerate() {
        let total = if is_get { call.timeout } else { call.timeout.saturating_sub(started.elapsed()) };
        if total.is_zero() {
            break;
        }
        let handoff = if is_get { total } else { total / (addresses.len() - index) as u32 };
        match request_once(kept, call, &address.address, total, handoff).await {
            Err(error) if is_get || !error.handed_off => failure = error,
            result => return result,
        }
    }
    Err(failure)
}

/// A GET uses a kept connection. A GET that fails on such a connection before any byte of the reply (the member closed it) goes again
/// on a new connection, one time, in the rest of the same timeout. Other methods always use a new connection: after a hand-off, a
/// failure on a used connection cannot tell whether the member has the request, and a POST must not go out two times.
async fn request_once(
    kept: &KeptConnections,
    call: &MemberCall<'_>,
    address: &str,
    total: Duration,
    handoff: Duration,
) -> Result<ClientReply, ClientError> {
    let started = Instant::now();
    let pool = (call.method == "GET").then_some(kept);
    let (error, stale) = match attempt(pool, call, address, total, handoff).await {
        Ok(reply) => return Ok(reply),
        Err(failure) => failure,
    };
    let left = total.saturating_sub(started.elapsed());
    if !stale || left.is_zero() {
        return Err(error);
    }
    attempt(None, call, address, left, left).await.map_err(|(error, _)| error)
}

/// The error comes with `true` when a used connection failed before the reply started, so another connection can try it again.
async fn attempt(
    pool: Option<&KeptConnections>,
    call: &MemberCall<'_>,
    address: &str,
    total: Duration,
    handoff: Duration,
) -> Result<ClientReply, (ClientError, bool)> {
    let security = Security::Pinned { config: call.config.clone(), fingerprint: call.fingerprint.into() };
    let target = Target { host: address.into(), port: call.port, security };
    let key = PoolKey { address: address.into(), port: call.port, pin: call.fingerprint.into() };
    let mut headers = vec![("accept-encoding", "gzip".to_owned())];
    if !call.etag.is_empty() {
        headers.push(("if-none-match", call.etag.into()));
    }
    let body = call.body.as_ref().map(|(bytes, content_type)| {
        headers.push(("content-type", (*content_type).into()));
        bytes.clone()
    });
    headers.extend(call.headers.iter().cloned());
    let limits = Limits { total: Some(total), handoff: Some(handoff), idle: None };
    let request = Call { method: call.method, path: call.path.into(), headers, body, limits };
    let request = self::request(&target, &request, pool.is_some()).map_err(|error| (error, false))?;
    let clock = Clock::new(limits);
    let used = pool.and_then(|pool| pool.take(&key));
    let reused = used.is_some();
    let cut = used.as_ref().map_or_else(Rc::default, |connection| connection.cut.clone());
    if let Some(pool) = pool {
        pool.mark_busy(&key, &cut);
    }
    let connection = match used {
        Some(mut connection) => {
            connection.reset(&clock.activity);
            connection
        }
        None => {
            // `close` also ends a connection that is not open yet, so no request goes to a member that left.
            let open = async {
                tokio::select! {
                    biased;
                    () = cut.wait() => Err(hang_up()),
                    connection = Connection::open(&target, &clock.activity) => connection,
                }
            };
            let connection = clock.run(open).await.map_err(|error| (error, false))?;
            Connection { cut, ..connection }
        }
    };
    let mut reply = exchange(connection, request, false, clock).await.map_err(|error| {
        let stale = reused && error.code != "timeout";
        (error, stale)
    })?;
    let sent = |error| (ClientError { handed_off: true, ..error }, false);
    let mut data = reply.bytes(call.max_bytes).await.map_err(sent)?;
    let (status, etag, encoding) = (reply.status, reply.header("etag"), reply.header("content-encoding"));
    if let Some(pool) = pool.filter(|_| reply.connection.stays && !reply.connection.out.needs_flush) {
        pool.give_back(key, reply.connection);
    }
    if encoding.as_deref() == Some("gzip") {
        let limit = call.max_bytes;
        let text = tokio::task::spawn_blocking(move || gunzip(&data, limit)).await.ok().flatten();
        data = text.ok_or_else(|| sent(ClientError::own("too-large")))?;
    }
    let body = if data.is_empty() {
        Lossless::Null
    } else {
        let invalid = |_| sent(ClientError { code: String::new(), ..ClientError::own("invalid-json") });
        js::read_lossless(&String::from_utf8_lossy(&data)).map_err(invalid)?
    };
    Ok(ClientReply { status, etag: etag.unwrap_or_default(), body, address: address.into() })
}

/// `gunzip(data, { maxOutputLength: limit })`; `None` for bad data and for more than `limit` bytes.
pub fn gunzip(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    unzip(data, limit, false)
}

fn unzip(mut data: &[u8], limit: usize, takes_cut_data: bool) -> Option<Vec<u8>> {
    let mut text = Vec::new();
    loop {
        // The crate gives the same error for a short text that is no gzip as for a cut one.
        if !data.iter().zip([0x1f, 0x8b, 8]).all(|(byte, wanted)| *byte == wanted) {
            return None;
        }
        let mut member = GzDecoder::new(data);
        read_to_limit(&mut member, &mut text, limit, takes_cut_data)?;
        data = member.into_inner();
        // Another member can follow; zeros after the last one do not count.
        if data.first().is_none_or(|byte| *byte == 0) {
            return Some(text);
        }
    }
}

/// The `deflate` coding: with the zlib head, or without it.
fn inflate(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut text = Vec::new();
    if data.first().is_some_and(|byte| byte & 0x0f == 8) {
        read_to_limit(&mut ZlibDecoder::new(data), &mut text, limit, true)?;
    } else {
        read_to_limit(&mut DeflateDecoder::new(data), &mut text, limit, true)?;
    }
    Some(text)
}

fn read_to_limit(reader: &mut impl Read, text: &mut Vec<u8>, limit: usize, takes_cut_data: bool) -> Option<()> {
    let left = limit - text.len();
    match reader.take((left as u64).saturating_add(1)).read_to_end(text) {
        Err(error) if !takes_cut_data || error.kind() != io::ErrorKind::UnexpectedEof => None,
        _ => (text.len() <= limit).then_some(()),
    }
}

/// `fetch(url, { headers, signal: AbortSignal.timeout(total) })` for a GET, with the whole body: it follows redirects and unpacks the body.
/// More than `max_bytes`, packed or not, give the error `too-large`.
pub async fn fetch(
    url: &str,
    headers: &[(&'static str, String)],
    web: &Arc<WebClient>,
    total: Duration,
    max_bytes: usize,
) -> Result<(u16, Vec<u8>), ClientError> {
    const MAX_REDIRECTS: usize = 20;
    let started = Instant::now();
    let failed = || ClientError::new("", "fetch failed");
    let mut url = Url::parse(url).map_err(|_| failed())?;
    let mut headers = headers.to_vec();
    // `https.request` names no protocol, and `fetch` does.
    let web = Arc::new(web.with_protocol());
    for _ in 0..=MAX_REDIRECTS {
        let (target, path) = Target::of(&url, &web).ok_or_else(failed)?;
        let mut all = vec![
            ("accept", "*/*".to_owned()),
            ("accept-language", "*".into()),
            ("sec-fetch-mode", "cors".into()),
            // GitHub refuses a request with no name.
            ("user-agent", "node".into()),
            // Node.js also takes `br` from an HTTPS server. shortcut: no Brotli decoder, add it when a server sends only that.
            ("accept-encoding", "gzip, deflate".into()),
            ("connection", "keep-alive".into()),
        ];
        all.retain(|(name, _)| headers.iter().all(|(given, _)| given != name));
        all.extend(headers.iter().cloned());
        let limits = Limits { total: Some(total.saturating_sub(started.elapsed())), ..Limits::default() };
        let mut reply = send(&target, Call { method: "GET", path, headers: all, body: None, limits }).await?;
        let next = reply.header("location").filter(|_| matches!(reply.status, 301 | 302 | 303 | 307 | 308));
        if let Some(next) = next {
            let next = url.join(&next).map_err(|_| failed())?;
            if next.origin() != url.origin() {
                headers.retain(|(name, _)| !["authorization", "proxy-authorization", "cookie", "host"].contains(name));
            }
            url = next;
            continue;
        }
        if reply.header("content-length").is_some_and(|length| js::parse_number(&length) > max_bytes as f64) {
            return Err(ClientError { handed_off: true, ..ClientError::own("too-large") });
        }
        let coding = reply.header("content-encoding").unwrap_or_default().to_ascii_lowercase();
        let mut body = reply.bytes(max_bytes).await?;
        // `fetch` takes packed data that is cut.
        let unpack: fn(&[u8], usize) -> Option<Vec<u8>> = match &*coding {
            "gzip" | "x-gzip" => |data, limit| unzip(data, limit, true),
            "deflate" => inflate,
            _ => return Ok((reply.status, body)),
        };
        if !body.is_empty() {
            let unpacked = tokio::task::spawn_blocking(move || unpack(&body, max_bytes)).await.ok().flatten();
            body = unpacked.ok_or_else(|| ClientError { handed_off: true, ..ClientError::own("too-large") })?;
        }
        return Ok((reply.status, body));
    }
    Err(failed())
}
