//! The HTTP client: which failure came before the request went out, time limits, and kept connections of members.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::future::{Future, poll_fn};
use std::io::{self, Read};
use std::net::{IpAddr, SocketAddr};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Waker};
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::process;
use asb_core::uri::decode_component;
use flate2::bufread::{DeflateDecoder, GzDecoder, ZlibDecoder};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1::{SendRequest, handshake};
use hyper::header::HeaderMap;
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpSocket, TcpStream, lookup_host};
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;
use url::Url;

use super::flag::Flag;
use super::message::{header_text, header_value};
use super::tls::{TlsFault, WebClient, fingerprint};

/// `code` is a `process::error_code`, a code of TLS, or one of ASB: `timeout`, `too-large`, `pin-mismatch`, `no-address`, `bad-http` (a reply that
/// is no good HTTP), and `cut-off` (an end inside a body).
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

    fn system(error: &io::Error) -> Self {
        Self::new(&process::error_code(error), format!("The connection failed: {error}"))
    }

    /// `closed` is the error when the server only closed the connection.
    fn of_hyper(error: &hyper::Error, closed: Self) -> Self {
        let causes = std::iter::successors(error.source(), |&cause| cause.source());
        let cause = causes.filter_map(|cause| cause.downcast_ref::<io::Error>()).next();
        // An alert that comes after the handshake, for example for a client with no certificate.
        if let Some(fault) = cause.and_then(TlsFault::of) {
            return Self::new(&fault.late_code(), fault.message);
        }
        match cause {
            Some(cause) if cause.raw_os_error().is_some() => Self::system(cause),
            // hyper has these kinds for a bad chunk.
            Some(cause) if matches!(cause.kind(), io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput) => {
                Self::new("bad-http", format!("The reply is no good HTTP: {cause}"))
            }
            _ if error.is_parse() => Self::new("bad-http", format!("The reply is no good HTTP: {error}")),
            _ => closed,
        }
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
        let url = Url::parse(url).ok()?;
        // Node.js decodes the user and the password, and throws for a wrong escape.
        decode_component(url.username())?;
        decode_component(url.password().unwrap_or_default())?;
        let (target, mut path) = Self::of(&url, web)?;
        // `url.search` has no question mark for an empty query.
        if url.query() == Some("") {
            path.pop();
        }
        Some((target, path))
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

/// The time limits of one request. Each one gives an error with the code `timeout`. A reply that its caller does not read has no limit: a caller that
/// passes the body on to a slow reader needs its own timer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// From the start to the end of the reply.
    pub total: Option<Duration>,
    /// From the start until the request goes out.
    pub handoff: Option<Duration>,
    /// For each step on its own: the connection, the request until the head of the reply, and each part of the body.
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
    handed_off: bool,
    /// Ends the request from another place.
    cut: Rc<Flag>,
}

impl Clock {
    fn new(limits: Limits) -> Self {
        Self { limits, started: Instant::now(), handed_off: false, cut: Rc::default() }
    }

    /// Runs one step of the request until the nearest time limit.
    async fn run<T>(&self, step: impl Future<Output = Result<T, ClientError>>) -> Result<T, ClientError> {
        let Limits { total, handoff, idle } = self.limits;
        let handoff = handoff.filter(|_| !self.handed_off);
        let from_start = [total, handoff].into_iter().flatten().map(|limit| self.started + limit);
        let limit = from_start.chain(idle.map(|limit| Instant::now() + limit)).min();
        let limited = async {
            match limit {
                Some(at) => {
                    tokio::time::timeout_at(at, step).await.unwrap_or_else(|_| Err(ClientError::own("timeout")))
                }
                None => step.await,
            }
        };
        let result = tokio::select! {
            biased;
            () = self.cut.wait() => Err(hang_up()),
            result = limited => result,
        };
        result.map_err(|error| ClientError { handed_off: self.handed_off, ..error })
    }
}

/// An open connection. It closes when this value goes away.
struct Connection {
    requests: SendRequest<Full<Bytes>>,
    /// The work of hyper on this connection, which runs only in `drive`; `None` after its end.
    work: Option<Pin<Box<dyn Future<Output = ()>>>>,
}

impl Connection {
    async fn open(target: &Target) -> Result<Self, ClientError> {
        let Ok(port) = u16::try_from(target.port) else {
            let message = format!("Port should be >= 0 and < 65536. Received type number ({}).", target.port);
            return Err(ClientError::new("ERR_SOCKET_BAD_PORT", message));
        };
        let stream = connect(&target.host, port).await?;
        let _ = stream.set_nodelay(true);
        let config = match &target.security {
            Security::Plain => return Self::start(stream).await,
            Security::Pinned { config, .. } => config.clone(),
            Security::Web(web) => web.config.clone(),
        };
        let refused = |TlsFault { code, message }| ClientError::new(code, message);
        // rustls refuses some names that Node.js takes, for example `a-.test`.
        let name = ServerName::try_from(target.host.clone()).map_err(|_| refused(TlsFault::OTHER))?;
        let stream =
            TlsConnector::from(config).connect(name.clone(), stream).await.map_err(|error| {
                match TlsFault::of(&error) {
                    Some(fault) => refused(fault),
                    None if error.raw_os_error().is_some() => ClientError::system(&error),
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
        Self::start(stream).await
    }

    /// Sends nothing.
    async fn start(stream: impl AsyncRead + AsyncWrite + Unpin + 'static) -> Result<Self, ClientError> {
        let (requests, connection) =
            handshake(TokioIo::new(stream)).await.map_err(|error| ClientError::of_hyper(&error, hang_up()))?;
        // The request or the body has the error too.
        let work = Box::pin(async { drop(connection.await) });
        Ok(Self { requests, work: Some(work) })
    }

    /// `false` when the server closed a free connection or sent something on it.
    fn is_open(&mut self) -> bool {
        let _ = pin!(drive(&mut self.work, std::future::pending::<()>())).poll(&mut Context::from_waker(Waker::noop()));
        self.requests.is_ready()
    }
}

/// Waits for `step` while hyper works on the connection. With no task for hyper, the connection closes at once with its value, and a command needs no
/// `LocalSet` for a request.
async fn drive<T>(work: &mut Option<Pin<Box<dyn Future<Output = ()>>>>, step: impl Future<Output = T>) -> T {
    let mut step = pin!(step);
    poll_fn(|context| {
        if work.as_mut().is_some_and(|work| work.as_mut().poll(context).is_ready()) {
            *work = None;
        }
        step.as_mut().poll(context)
    })
    .await
}

fn hang_up() -> ClientError {
    ClientError::new("ECONNRESET", "socket hang up")
}

/// Opens a TCP connection. The addresses of a name go one after the other, IPv4 and IPv6 in turn, and each one but the last gets 250 ms.
async fn connect(host: &str, port: u16) -> Result<TcpStream, ClientError> {
    let addresses = match host.parse::<IpAddr>() {
        Ok(address) => vec![(address, port).into()],
        Err(_) => in_turn(lookup_host((host, port)).await.map(Iterator::collect).unwrap_or_default()),
    };
    let mut first_error = None;
    for (index, address) in addresses.iter().enumerate() {
        let attempt = async {
            let socket = if address.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
            #[cfg(windows)]
            asb_core::loopback::refuse_at_once(&socket, address.ip());
            socket.connect(*address).await
        };
        let result = if index + 1 < addresses.len() {
            let limited = tokio::time::timeout(Duration::from_millis(250), attempt).await;
            limited.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        } else {
            attempt.await
        };
        match result {
            Ok(stream) => return Ok(stream),
            Err(error) => first_error.get_or_insert_with(|| {
                ClientError::new(&process::error_code(&error), format!("Cannot connect to {address}: {error}"))
            }),
        };
    }
    Err(first_error.unwrap_or_else(|| ClientError::new("no-address", format!("Cannot find the address of {host}."))))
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
    headers: HeaderMap,
    body: Incoming,
    connection: Connection,
    clock: Clock,
}

impl fmt::Debug for IncomingReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("IncomingReply").field("status", &self.status).finish_non_exhaustive()
    }
}

impl IncomingReply {
    /// All values of this header in one text.
    pub fn header(&self, name: &str) -> Option<String> {
        header_text(&self.headers, name)
    }

    /// The next part of the body, or `None` at its end.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, ClientError> {
        let Self { body, connection, clock, .. } = self;
        let part = async {
            while let Some(frame) = body.frame().await {
                let frame =
                    frame.map_err(|error| ClientError::of_hyper(&error, ClientError::new("cut-off", "aborted")))?;
                // The lines after a chunked body are no part of it.
                if let Ok(part) = frame.into_data() {
                    return Ok(Some(part));
                }
            }
            Ok(None)
        };
        clock.run(drive(&mut connection.work, part)).await
    }

    /// Waits until the connection takes another request, after the complete body. `false` when it does not, for example when the server closes it.
    async fn frees_connection(&mut self) -> bool {
        let Connection { requests, work } = &mut self.connection;
        let ready = async { requests.ready().await.map_err(|error| ClientError::of_hyper(&error, hang_up())) };
        self.clock.run(drive(work, ready)).await.is_ok()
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

/// Sends one request on a new connection, and gives the head of the reply.
pub async fn send(target: &Target, call: Call) -> Result<IncomingReply, ClientError> {
    let request = request(target, &call, false)?;
    let clock = Clock::new(call.limits);
    let connection = clock.run(Connection::open(target)).await?;
    exchange(connection, request, clock).await
}

async fn exchange(
    mut connection: Connection,
    request: Request<Full<Bytes>>,
    mut clock: Clock,
) -> Result<IncomingReply, ClientError> {
    // From here on, no error proves that the server did not get the request, also not one that hyper calls canceled.
    clock.handed_off = true;
    let reply = connection.requests.send_request(request);
    let reply = async { reply.await.map_err(|error| ClientError::of_hyper(&error, hang_up())) };
    let (head, body) = clock.run(drive(&mut connection.work, reply)).await?.into_parts();
    Ok(IncomingReply { status: head.status.as_u16(), headers: head.headers, body, connection, clock })
}

/// The complete request. Its errors come before the connection.
fn request(target: &Target, call: &Call, keep: bool) -> Result<Request<Full<Bytes>>, ClientError> {
    let path: Uri = call
        .path
        .parse()
        .map_err(|_| ClientError::new("ERR_UNESCAPED_CHARACTERS", "Request path contains unescaped characters"))?;
    let body = call.body.clone().unwrap_or_default();
    // An error text shows the name of the host line.
    let mut own = vec![("Host", target.name()), ("connection", if keep { "keep-alive" } else { "close" }.into())];
    if !body.is_empty() || !matches!(call.method, "GET" | "HEAD" | "DELETE" | "OPTIONS" | "TRACE") {
        own.push(("content-length", body.len().to_string()));
    }
    own.retain(|(name, _)| !call.headers.iter().any(|(given, _)| given.eq_ignore_ascii_case(name)));
    let mut request = Request::builder().method(call.method).uri(path);
    for (name, value) in call.headers.iter().chain(&own) {
        let value = header_value(value).ok_or_else(|| {
            ClientError::new("ERR_INVALID_CHAR", format!("Invalid character in header content [\"{name}\"]"))
        })?;
        request = request.header(*name, value);
    }
    request.body(Full::new(body)).map_err(|error| ClientError::new("", error.to_string()))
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
    /// The requests that run, by pin.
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
        // The requests of the others ended.
        busy.retain(|(_, cut)| Rc::strong_count(cut) > 1);
        busy.push((key.pin.clone(), cut.clone()));
    }

    fn give_back(&self, key: PoolKey, mut connection: Connection) {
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
    if let Some(pool) = pool {
        // `close` also ends a connection that is not open yet, so no request goes to a member that left.
        pool.mark_busy(&key, &clock.cut);
    }
    let connection = match used {
        Some(connection) => connection,
        None => clock.run(Connection::open(&target)).await.map_err(|error| (error, false))?,
    };
    let mut reply = exchange(connection, request, clock).await.map_err(|error| {
        let stale = reused && error.code != "timeout";
        (error, stale)
    })?;
    let sent = |error| (ClientError { handed_off: true, ..error }, false);
    let mut data = reply.bytes(call.max_bytes).await.map_err(sent)?;
    let (status, etag, encoding) = (reply.status, reply.header("etag"), reply.header("content-encoding"));
    if let Some(pool) = pool
        && reply.frees_connection().await
    {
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
        js::parse_lossless(&String::from_utf8_lossy(&data)).map_err(invalid)?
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
