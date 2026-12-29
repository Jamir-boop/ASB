//! The HTTP requests of the board to the engine on this PC, and the text of each failure.
//!
//! As in the baseline: no proxy, and one connection for each request.

use std::collections::HashMap;
use std::error::Error;
use std::ffi::OsString;
use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use flate2::{Crc, Decompress, FlushDecompress, Status};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1::{self, SendRequest};
use hyper::ext::ReasonPhrase;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Response, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep};

pub use hyper::Method;

use crate::logic::chat_rules::{CHAT_FAILED, CHAT_NONE, MESSAGE_FAILED, ROUTE_NOT_AVAILABLE};
use crate::logic::machine_text::is_machine_name;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};

pub const ACTIVITY_NO_ENGINE: &str = "The ASB engine does not answer.\nStart it in a terminal:";
pub const ACTIVITY_ENGINE_COMMAND: &str = "asb engine start";

/// The baseline sends the version of its Python here.
const USER_AGENT: &str = "Python-urllib/3.13";
/// The most bytes that count of an error reply.
const ERROR_BODY_LIMIT: usize = 8192;

/// A failed request, with the text for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestError {
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Data(Row),
    /// Status 304: the client has the current data.
    NotModified,
}

/// The token that the engine asks for on the routes that change something. A board that a person starts has it from the environment, else it comes
/// with the engine address.
static SOURCE_TOKEN: LazyLock<RwLock<String>> =
    LazyLock::new(|| RwLock::new(token_text(std::env::var_os("ASB_SOURCE_TOKEN"))));

/// A token with other bytes than UTF-8 keeps a character that no header can have, so a request with it fails here, as in Python.
fn token_text(token: Option<OsString>) -> String {
    token.map_or_else(String::new, |token| token.to_string_lossy().into_owned())
}

pub fn source_token() -> String {
    SOURCE_TOKEN.read().unwrap_or_else(PoisonError::into_inner).clone()
}

pub fn set_source_token(token: &str) {
    *SOURCE_TOKEN.write().unwrap_or_else(PoisonError::into_inner) = token.into();
}

/// The body of a POST. A GET has none.
#[derive(Clone, Copy, Debug)]
pub enum Body<'a> {
    /// No value and an empty value are `{}`.
    Json(Option<&'a Value>),
    Bytes(&'a [u8]),
}

/// A request to the engine: `Request { headers: ..., ..Request::new(base, route, method) }.send(None)`.
#[derive(Clone, Debug)]
pub struct Request<'a> {
    pub base: &'a str,
    pub route: &'a str,
    pub method: Method,
    pub body: Body<'a>,
    /// More headers, for example `If-Match`.
    pub headers: &'a [(&'a str, &'a str)],
    /// The body and the reply are values of `py::json_loads_lossless`: for data that goes to a file or comes from one.
    pub is_lossless: bool,
}

/// Sends a request and waits for the reply. `etag` holds the tag of the data that the caller has, and gets the tag of the reply.
pub fn request_json(
    base: &str,
    route: &str,
    method: Method,
    body: Option<&Value>,
    etag: Option<&mut Option<String>>,
) -> Result<Reply, RequestError> {
    Request { body: Body::Json(body), ..Request::new(base, route, method) }.send(etag)
}

impl<'a> Request<'a> {
    pub fn new(base: &'a str, route: &'a str, method: Method) -> Self {
        Self { base, route, method, body: Body::Json(None), headers: &[], is_lossless: false }
    }

    pub fn send(&self, etag: Option<&mut Option<String>>) -> Result<Reply, RequestError> {
        self.send_with_token(&source_token(), etag)
    }

    /// [`Request::send`] with another token than the one of this process.
    pub fn send_with_token(&self, token: &str, etag: Option<&mut Option<String>>) -> Result<Reply, RequestError> {
        let target = Target::new(self.route, &self.method);
        let known_tag = etag.as_ref().and_then(|etag| etag.as_deref());
        let headers = self.header_map(&target, token, known_tag);
        let is_conditional = headers.as_ref().is_ok_and(|headers| headers.contains_key(header::IF_NONE_MATCH));
        let reply = headers.and_then(|headers| self.exchange(&target, headers));
        let failure = match reply {
            Ok((reply, tag)) => {
                if let Some(etag) = etag {
                    *etag = tag;
                }
                return Ok(Reply::Data(reply));
            }
            Err(Failure::Status(304, _)) if is_conditional => return Ok(Reply::NotModified),
            Err(Failure::TooDeep(text)) => return Err(RequestError { text }),
            Err(failure) => failure,
        };
        Err(RequestError { text: target.failure_text(&failure) })
    }

    /// The time limit of the connection and of each read.
    pub fn time_limit(&self) -> Duration {
        Target::new(self.route, &self.method).time_limit()
    }

    fn header_map(&self, target: &Target, token: &str, etag: Option<&str>) -> Result<HeaderMap, Failure> {
        let mut headers = HeaderMap::new();
        let mut set = |name: &str, value: &str| {
            let name = HeaderName::try_from(name).map_err(|_| Failure::Other)?;
            headers.insert(name, header_value(value)?);
            Ok::<_, Failure>(())
        };
        set("user-agent", USER_AGENT)?;
        set("accept", "application/json")?;
        set("accept-encoding", "gzip")?;
        for (name, value) in self.headers {
            set(name, value)?;
        }
        if let Some(etag) = etag.filter(|etag| !etag.is_empty() && target.has_tag()) {
            set("if-none-match", etag)?;
        }
        if !token.is_empty() && target.needs_token() {
            set("x-asb-source-token", token)?;
        }
        if target.is_post {
            set("origin", self.base)?;
            set("content-type", "application/json")?;
        }
        set("connection", "close")?;
        Ok(headers)
    }

    fn body(&self) -> Vec<u8> {
        match self.body {
            Body::Bytes(bytes) => bytes.into(),
            Body::Json(value) => match value.filter(|value| py::truthy(value)) {
                None => b"{}".into(),
                Some(value) if self.is_lossless => py::json_dumps_lossless(value).into(),
                Some(value) => py::json_dumps(value).into(),
            },
        }
    }

    /// The object of a good reply, and its tag.
    fn exchange(&self, target: &Target, headers: HeaderMap) -> Result<(Row, Option<String>), Failure> {
        let body = target.is_post.then(|| Bytes::from(self.body()));
        let url = format!("{}{}", self.base, self.route);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(Failure::of_io)?;
        let reply = runtime.block_on(fetch(
            &url,
            self.method.clone(),
            headers,
            body,
            target.time_limit(),
            target.reads_error_body(),
        ));
        let (headers, data) = reply.map_err(|fault| fault.failure)?;
        // The engine compresses the session list for a client that asks.
        let is_gzip = headers.get(header::CONTENT_ENCODING).is_some_and(|encoding| encoding == "gzip");
        let data = if is_gzip { gunzip(&data)? } else { data };
        let result = if self.is_lossless { py::json_loads_bytes_lossless(&data) } else { py::json_loads_bytes(&data) };
        let result = result.map_err(|text| {
            // The baseline does not map this error of Python to the text of the route.
            if text.starts_with("maximum recursion depth exceeded") { Failure::TooDeep(text) } else { Failure::Other }
        })?;
        let result = object_of(result).ok_or(Failure::Other)?;
        if target.success_key().is_some_and(|key| !result.truthy(key)) {
            return Err(Failure::Other);
        }
        Ok((result, headers.get(header::ETAG).map(latin1_text)))
    }
}

/// `json.load(LOCAL_HTTP.open(Request(url, data=body, headers=headers, method=method), timeout=limit))` of the tray. The error is `str(error)` of Python.
pub fn open_json(
    url: &str,
    method: Method,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
    limit: Duration,
) -> Result<Value, String> {
    let mut map = HeaderMap::new();
    let own = [("accept-encoding", "identity"), ("user-agent", USER_AGENT)];
    for (name, value) in own.iter().chain(headers).chain(&[("connection", "close")]) {
        let name = HeaderName::try_from(*name).map_err(|error| error.to_string())?;
        map.insert(name, header_value(value).map_err(|_| "Invalid header value".to_owned())?);
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    let runtime = runtime.map_err(|error| Fault::of_connection(&error).text)?;
    let reply = runtime.block_on(fetch(url, method, map, body.map(Bytes::from), limit, false));
    py::json_loads_bytes(&reply.map_err(|fault| fault.text)?.1)
}

/// The object of a value of `py::json_loads`, which also has an object for a number like `NaN`.
pub(super) fn object_of(value: Value) -> Option<Row> {
    match value {
        value if py::float_of(&value).is_some() => None,
        Value::Object(row) => Some(row),
        _ => None,
    }
}

/// Why a request failed.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The reply has another status than 2xx. The object of its body is there only when it is valid and the texts need it.
    Status(u16, Option<Row>),
    /// No complete reply because of the system, an `OSError` in Python, with its reason.
    System(String),
    /// JSON that is nested too deep, with the text of Python.
    TooDeep(String),
    /// The reply, or a value of the request, is not valid.
    Other,
}

impl Failure {
    pub fn of_io(error: io::Error) -> Self {
        Self::System(system_text(&error))
    }

    fn status(&self) -> Option<u16> {
        match self {
            Self::Status(status, _) => Some(*status),
            _ => None,
        }
    }

    /// A text of the error reply, or an empty one.
    fn detail(&self, key: &str) -> &str {
        match self {
            Self::Status(_, Some(payload)) => payload.text(key),
            _ => "",
        }
    }
}

/// A failure with `str(error)` of its error in Python. The board shows the texts of its routes, and the tray this one.
struct Fault {
    failure: Failure,
    text: String,
}

impl Fault {
    /// An error before the reply, which `urllib` puts in an `URLError`.
    fn of_connection(error: &io::Error) -> Self {
        Self { failure: Failure::System(system_text(error)), text: format!("<urlopen error {}>", os_error_text(error)) }
    }
}

impl From<Failure> for Fault {
    /// Of a request that the tray cannot send: its address is always one of the engine.
    fn from(failure: Failure) -> Self {
        let text = if let Failure::System(reason) = &failure { reason.clone() } else { String::new() };
        Self { failure, text }
    }
}

/// `str(error)` of an `OSError` with no path
pub fn os_error_text(error: &io::Error) -> String {
    let text = system_text(error);
    error.raw_os_error().map_or(text.clone(), |code| format!("[Errno {code}] {text}"))
}

/// `error.strerror or str(error)` of the `OSError`
pub fn system_text(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => py::locale::strerror(code),
        None if error.kind() == io::ErrorKind::TimedOut => "timed out".into(),
        None => error.to_string(),
    }
}

/// The part of the API of a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Area {
    Sources,
    Bridge,
    Phone,
    Group,
    Service,
    Palette,
    Agent,
    Engine,
    Activity,
    Usage,
    Thread,
    Other,
}

struct Target<'a> {
    route: &'a str,
    /// The route without its query
    path: &'a str,
    is_post: bool,
    area: Area,
}

impl<'a> Target<'a> {
    fn new(route: &'a str, method: &Method) -> Self {
        let path = route.split('?').next().unwrap_or(route);
        let has_name =
            |name: &str| path.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        let area = if has_name("/api/sources") {
            Area::Sources
        } else if has_name("/api/bridge") {
            Area::Bridge
        } else if has_name("/api/phone") {
            Area::Phone
        } else if has_name("/api/group") {
            Area::Group
        } else if path == "/api/service" {
            Area::Service
        } else if path == "/api/palette" {
            Area::Palette
        } else if path.starts_with("/api/agent/") {
            Area::Agent
        } else if path.starts_with("/api/engine/") {
            Area::Engine
        } else if path.starts_with("/api/activity/") {
            Area::Activity
        } else if path.starts_with("/api/usage/") {
            Area::Usage
        } else if path.starts_with("/api/threads/") {
            Area::Thread
        } else {
            Area::Other
        };
        Self { route, path, is_post: method == Method::POST, area }
    }

    /// Whether the engine gives a tag for this data.
    fn has_tag(&self) -> bool {
        !self.is_post && matches!(self.path, "/api/dashboard" | "/api/activity/messages" | "/api/activity/usage")
    }

    fn needs_token(&self) -> bool {
        match self.area {
            Area::Sources | Area::Bridge => self.is_post,
            Area::Activity | Area::Thread | Area::Other => false,
            _ => true,
        }
    }

    fn time_limit(&self) -> Duration {
        // Join and leave wait for the other machines. An update replies after the machine has the package (at most 60 s).
        // Usage exports, imports, and backups read or write all the usage records.
        Duration::from_secs(match (self.is_post, self.path) {
            (true, "/api/bridge/install") => 420,
            (true, "/api/group/join" | "/api/group/leave") => 30,
            (true, "/api/group/update") => 90,
            (false, "/api/usage/export") | (true, "/api/usage/backup/now" | "/api/usage/import") => 120,
            _ => 15,
        })
    }

    /// The field that must be true in a good reply.
    fn success_key(&self) -> Option<&'static str> {
        if !self.is_post || !matches!(self.area, Area::Sources | Area::Activity | Area::Thread | Area::Other) {
            return None;
        }
        Some(if self.path.ends_with("/message") {
            "sent"
        } else if self.path.ends_with("/answer") {
            "answered"
        } else if self.route.ends_with("/open") {
            "opened"
        } else if self.route.ends_with("/mark-unread") {
            "marked"
        } else {
            "changed"
        })
    }

    /// Whether the text of a failure depends on the body of the error reply. If not, the board does not wait for it.
    fn reads_error_body(&self) -> bool {
        match self.area {
            Area::Other => false,
            Area::Thread => self.is_post || ["/answer", "/chat", "/message"].iter().any(|end| self.path.ends_with(end)),
            _ => true,
        }
    }

    fn failure_text(&self, failure: &Failure) -> String {
        let status = failure.status();
        let detail = failure.detail("error");
        let detail_or = |text: &str| if detail.is_empty() { text } else { detail }.to_owned();
        let subject = match self.area {
            Area::Thread if self.path.ends_with("/answer") => {
                // The card maps the code and the engine text (`chat_rules::answer_outcome`).
                return format!("{}:{detail}", status.unwrap_or(0));
            }
            Area::Thread if self.path.ends_with("/chat") => {
                return match status {
                    Some(404) if detail == ROUTE_NOT_AVAILABLE => detail,
                    Some(404) => CHAT_NONE,
                    _ => CHAT_FAILED,
                }
                .into();
            }
            Area::Thread if self.path.ends_with("/message") => {
                return if matches!(status, None | Some(503)) { MESSAGE_FAILED.into() } else { detail_or("Not sent.") };
            }
            Area::Thread | Area::Other => return self.session_failure_text(failure),
            Area::Activity => {
                return match failure {
                    // An engine from before the activity routes answers 404.
                    Failure::Status(404, _) => {
                        "This ASB engine has no activity data. Update ASB, then try again.".into()
                    }
                    // No HTTP response: the last line is the system reason, which the error page shows dim under the text.
                    Failure::System(reason) => format!("{ACTIVITY_NO_ENGINE}\n{reason}"),
                    _ => detail_or("Cannot load the activity. Check that ASB is running, then try again."),
                };
            }
            // An engine from before the usage backups answers 404.
            Area::Usage if status == Some(404) => {
                return "This ASB engine has no usage backups. Update ASB, then try again.".into();
            }
            Area::Bridge => "ASB Bridge",
            Area::Phone => "phone access",
            Area::Group => {
                let suggestion = failure.detail("suggestion");
                let has_text = matches!(failure, Failure::Status(_, Some(payload)) if payload.get("error").is_some_and(Value::is_string));
                if has_text && is_machine_name(suggestion) {
                    return format!("{detail} Try the name {suggestion}.");
                }
                "the machine group"
            }
            Area::Service => "the ASB service",
            Area::Palette => "the phone palette",
            Area::Agent => "the native UI status",
            Area::Engine => "ASB",
            Area::Usage => "usage backups",
            Area::Sources => "profiles",
        };
        detail_or(&format!("Cannot load or change {subject}. Check that ASB is running, then try again."))
    }

    fn session_failure_text(&self, failure: &Failure) -> String {
        if let (Some(status), true, Area::Thread) = (failure.status(), self.is_post, self.area) {
            // The engine tells why a session does not open or change; the fixed texts below can point to the wrong cause.
            let (reason, error) = (failure.detail("detail"), failure.detail("error"));
            if self.path.ends_with("/open") {
                if status == 500 && !reason.is_empty() {
                    return format!("Cannot open this session: {reason}");
                }
                if status == 404 {
                    return "Cannot open this session. Refresh the session list, then try again.".into();
                }
            } else if status == 400 && !error.is_empty() {
                return error.into();
            }
        }
        if self.route.ends_with("/open") {
            "Cannot open this session. Check the app link handler, then try again."
        } else if self.route == "/api/settings/unread" {
            "Cannot change the unread setting. Check that ASB is running, then try again."
        } else if self.is_post {
            "Cannot change this session. Refresh the session list, then try again."
        } else {
            "Cannot load sessions. Check that ASB is running, then refresh."
        }
        .into()
    }
}

/// Python writes and reads a header as Latin-1.
fn header_value(text: &str) -> Result<HeaderValue, Failure> {
    let bytes: Option<Vec<u8>> = text.chars().map(|char| u8::try_from(char).ok()).collect();
    bytes.and_then(|bytes| HeaderValue::from_bytes(&bytes).ok()).ok_or(Failure::Other)
}

fn latin1_text(value: &HeaderValue) -> String {
    value.as_bytes().iter().map(|byte| char::from(*byte)).collect()
}

/// `gzip.decompress(data)`
fn gunzip(data: &[u8]) -> Result<Vec<u8>, Failure> {
    let mut out = Vec::new();
    let mut rest = data;
    while let Some(magic) = rest.get(..rest.len().min(2)).filter(|magic| !magic.is_empty()) {
        // These errors are an `OSError` in Python, and the ones of the compressed data are not.
        if magic != [0x1f, 0x8b] {
            return Err(Failure::System(format!("Not a gzipped file ({})", bytes_repr(magic))));
        }
        let head = gzip_head_length(rest)?;
        let start = out.len();
        let (used, member) = inflate(&rest[head..], out)?;
        out = member;
        let end = &rest[head + used..];
        let (checksum, end) = end.split_first_chunk::<4>().ok_or(Failure::Other)?;
        let (length, end) = end.split_first_chunk::<4>().ok_or(Failure::Other)?;
        let mut crc = Crc::new();
        crc.update(&out[start..]);
        if u32::from_le_bytes(*checksum) != crc.sum() {
            return Err(Failure::System("CRC check failed".into()));
        }
        if u32::from_le_bytes(*length) != crc.amount() {
            return Err(Failure::System("Incorrect length of data produced".into()));
        }
        let zeros = end.iter().take_while(|byte| **byte == 0).count();
        rest = &end[zeros..];
    }
    Ok(out)
}

/// The length of the header of a gzip member.
fn gzip_head_length(data: &[u8]) -> Result<usize, Failure> {
    let head = data.get(..10).ok_or(Failure::Other)?;
    let (method, flags) = (head[2], head[3]);
    if method != 8 {
        return Err(Failure::System("Unknown compression method".into()));
    }
    let mut at = 10;
    if flags & 4 != 0 {
        let length = data.get(at..at + 2).ok_or(Failure::Other)?;
        at += 2 + usize::from(u16::from_le_bytes([length[0], length[1]]));
    }
    // A file name and a comment, each with a zero at its end
    for flag in [8, 16] {
        if flags & flag != 0 {
            let text = data.get(at..).ok_or(Failure::Other)?;
            at += text.iter().position(|byte| *byte == 0).map_or(text.len(), |length| length + 1);
        }
    }
    at += if flags & 2 != 0 { 2 } else { 0 };
    if at <= data.len() { Ok(at) } else { Err(Failure::Other) }
}

/// Adds the content of the compressed data to `out`. Also gives the length of the compressed data.
fn inflate(data: &[u8], mut out: Vec<u8>) -> Result<(usize, Vec<u8>), Failure> {
    let mut stream = Decompress::new(false);
    loop {
        out.reserve(data.len().max(32 * 1024));
        let before = (stream.total_in(), stream.total_out());
        let input = &data[before.0 as usize..];
        match stream.decompress_vec(input, &mut out, FlushDecompress::None).map_err(|_| Failure::Other)? {
            Status::StreamEnd => return Ok((stream.total_in() as usize, out)),
            // The data ends too early.
            _ if before == (stream.total_in(), stream.total_out()) => return Err(Failure::Other),
            _ => {}
        }
    }
}

/// `repr(data)` of bytes
fn bytes_repr(data: &[u8]) -> String {
    let quote = if data.contains(&b'\'') && !data.contains(&b'"') { '"' } else { '\'' };
    let mut text = format!("b{quote}");
    for byte in data {
        match char::from(*byte) {
            '\t' => text += "\\t",
            '\n' => text += "\\n",
            '\r' => text += "\\r",
            char if char == quote || char == '\\' => text.extend(['\\', char]),
            char @ ' '..='~' => text.push(char),
            _ => text += &format!("\\x{byte:02x}"),
        }
    }
    text.push(quote);
    text
}

/// The host with its port, and the path with its query, as `urllib` takes them from an address.
fn split_url(url: &str) -> Result<(&str, String), Failure> {
    let url = py::strip(url);
    let url = url.rsplit_once('#').map_or(url, |(url, _)| url);
    let (scheme, rest) = url.split_once(':').ok_or(Failure::Other)?;
    if !scheme.eq_ignore_ascii_case("http") {
        return Err(Failure::System(format!("unknown url type: {}", scheme.to_lowercase())));
    }
    let rest = rest.strip_prefix("//").ok_or_else(|| Failure::System("no host given".into()))?;
    let (host, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    Ok((host, if path.starts_with('/') { path.into() } else { format!("/{path}") }))
}

/// Where `HTTPConnection(host)` of Python connects to. `local_base_url` lets a tab and an empty user through, and Python then takes them as a
/// part of the port or the host.
fn addresses_of(host: &str) -> Result<Vec<SocketAddr>, Failure> {
    let (name, port) = host.rsplit_once(':').unwrap_or((host, "80"));
    // `InvalidURL` is no error of the system.
    let port = py::strip(port).parse().map_err(|_| Failure::Other)?;
    if name.contains(|char| char <= ' ' || char == '\x7f') {
        return Err(Failure::Other);
    }
    if let Ok(address) = name.parse::<IpAddr>() {
        return Ok(vec![(address, port).into()]);
    }
    // The thread of the request waits for the name service, as in Python.
    let found = (name, port).to_socket_addrs().map_err(|error| match error.raw_os_error() {
        _ if cfg!(windows) => Failure::System("getaddrinfo failed".into()),
        Some(_) => Failure::of_io(error),
        None => {
            let text = error.to_string();
            Failure::System(text.strip_prefix("failed to lookup address information: ").unwrap_or(&text).into())
        }
    })?;
    Ok(found.collect())
}

/// The headers and the body of a 2xx reply.
async fn fetch(
    url: &str,
    mut method: Method,
    mut headers: HeaderMap,
    mut body: Option<Bytes>,
    limit: Duration,
    reads_error_body: bool,
) -> Result<(HeaderMap, Vec<u8>), Fault> {
    let mut url = url.to_owned();
    let mut visited: HashMap<String, usize> = HashMap::new();
    loop {
        let (host, path) = split_url(&url)?;
        headers.insert(header::HOST, header_value(host)?);
        let uri: Uri =
            Some(&path).filter(|path| path.is_ascii()).and_then(|path| path.parse().ok()).ok_or(Failure::Other)?;
        let mut request = hyper::Request::new(Full::new(body.clone().unwrap_or_default()));
        *request.method_mut() = method.clone();
        *request.uri_mut() = uri;
        *request.headers_mut() = headers.clone();
        let mut connection = Connection::connect(host, limit).await?;
        let reply = connection.reply(request).await?;
        let status = reply.status();
        if status.is_success() {
            let headers = reply.headers().clone();
            return Ok((headers, connection.read(reply).await?));
        }
        let next = redirect_url(&url, &method, &reply)
            .filter(|next| visited.len() < 10 && visited.get(next).is_none_or(|count| *count < 4));
        let Some(next) = next else {
            let text = format!("HTTP Error {}: {}", status.as_u16(), reason_of(&reply));
            let payload = if reads_error_body { connection.read_error(reply).await } else { None };
            return Err(Fault { failure: Failure::Status(status.as_u16(), payload), text });
        };
        connection.read(reply).await?;
        headers.remove(header::CONTENT_TYPE);
        method = Method::GET;
        body = None;
        *visited.entry(next.clone()).or_default() += 1;
        url = next;
    }
}

/// The reason of the status line. hyper gives it only when it is not the usual one.
fn reason_of(reply: &Response<Incoming>) -> String {
    let own = reply.extensions().get::<ReasonPhrase>();
    let latin1 = |reason: &ReasonPhrase| reason.as_bytes().iter().map(|byte| char::from(*byte)).collect::<String>();
    own.map_or_else(
        || reply.status().canonical_reason().unwrap_or_default().into(),
        |own| py::strip(&latin1(own)).into(),
    )
}

/// The address of a redirect that `urllib` follows. The engine sends none.
// shortcut: only an `http` address or an absolute path; add the other forms when an engine sends one.
fn redirect_url(url: &str, method: &Method, reply: &Response<Incoming>) -> Option<String> {
    let follows = match reply.status() {
        StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER => true,
        StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT => method == Method::GET,
        _ => false,
    };
    let location = reply.headers().get(header::LOCATION).filter(|_| follows)?.to_str().ok()?;
    if location.starts_with("http://") {
        return Some(location.into());
    }
    let (host, _) = split_url(url).ok()?;
    (location.starts_with('/') && !location.starts_with("//")).then(|| format!("http://{host}{location}"))
}

/// One connection to the engine, for one request. Each step of the socket has a time limit, as a socket of Python has it: the connection, the
/// complete request, and each read. As in Python, the first read comes after the last write: an early reply counts only when the engine takes the complete
/// request, and an error of the socket is the one of the step that Python does then. It works only in a tokio runtime with one thread, and ends with it.
pub struct Connection {
    sender: SendRequest<Full<Bytes>>,
    steps: Arc<Steps>,
}

impl Connection {
    /// `host` is `<address>:<port>`.
    pub async fn open(host: &str, limit: Duration) -> Result<Self, Failure> {
        Self::connect(host, limit).await.map_err(|fault| fault.failure)
    }

    async fn connect(host: &str, limit: Duration) -> Result<Self, Fault> {
        let timed_out = |_| Fault::of_connection(&io::ErrorKind::TimedOut.into());
        let addresses = addresses_of(host)?;
        let stream = tokio::time::timeout(limit, TcpStream::connect(&*addresses)).await.map_err(timed_out)?;
        let stream = stream.map_err(|error| Fault::of_connection(&error))?;
        let steps = Arc::new(Steps { limit: Mutex::new(Some(limit)), ..Steps::default() });
        let stream = TimedStream {
            stream,
            steps: steps.clone(),
            deadline: Box::pin(tokio::time::sleep(limit)),
            request: RequestState::Waiting,
        };
        // Python takes a header with several lines.
        let mut builder = http1::Builder::new();
        builder.allow_obsolete_multiline_headers_in_responses(true);
        let (sender, connection) = builder.handshake(TokioIo::new(stream)).await.map_err(|_| Failure::Other)?;
        // Its error also comes to the request or the body that waits.
        tokio::spawn(connection);
        Ok(Self { sender, steps })
    }

    pub async fn send(&mut self, request: hyper::Request<Full<Bytes>>) -> Result<Response<Incoming>, Failure> {
        self.reply(request).await.map_err(|fault| fault.failure)
    }

    async fn reply(&mut self, request: hyper::Request<Full<Bytes>>) -> Result<Response<Incoming>, Fault> {
        self.sender.send_request(request).await.map_err(|error| {
            let failure = self.failure(&error);
            let text = match (io_error(&error), &failure) {
                (Some(error), Failure::System(_)) if !self.steps.is_sent.load(Ordering::Relaxed) => {
                    return Fault::of_connection(error);
                }
                (Some(error), Failure::System(_)) => os_error_text(error),
                (_, Failure::System(reason)) => reason.clone(),
                // `BadStatusLine`
                _ => self.steps.first_line().iter().map(|byte| char::from(*byte)).collect(),
            };
            Fault { failure, text }
        })
    }

    /// `socket.settimeout(None)`: from now on, a read can wait for ever.
    pub fn clear_time_limit(&self) {
        *self.steps.limit() = None;
    }

    /// The failure for an error of a request or a body of this connection.
    pub fn failure(&self, error: &hyper::Error) -> Failure {
        match io_error(error) {
            // hyper reports the early end of a body as an error of the stream; in Python it is no error of the system.
            Some(error) if error.raw_os_error().is_some() || error.kind() == io::ErrorKind::TimedOut => {
                Failure::System(system_text(error))
            }
            None if !self.steps.has_data.load(Ordering::Relaxed) => {
                Failure::System("Remote end closed connection without response".into())
            }
            _ => Failure::Other,
        }
    }

    /// The complete body
    async fn read(&self, mut reply: Response<Incoming>) -> Result<Vec<u8>, Fault> {
        let length = reply.headers().get(header::CONTENT_LENGTH).and_then(|length| length.to_str().ok()?.parse().ok());
        let mut data = Vec::new();
        while let Some(frame) = reply.frame().await {
            let frame = frame.map_err(|error| {
                let failure = self.failure(&error);
                let text = match io_error(&error) {
                    Some(error) if failure != Failure::Other => os_error_text(error),
                    // shortcut: Python does not count the part of a chunk that is not complete; the engine sends its chunks in one small write.
                    _ => incomplete_text(data.len(), length),
                };
                Fault { failure, text }
            })?;
            if let Ok(chunk) = frame.into_data() {
                data.extend_from_slice(&chunk);
            }
        }
        Ok(data)
    }

    /// The object in the first `ERROR_BODY_LIMIT` bytes of the body.
    async fn read_error(&self, mut reply: Response<Incoming>) -> Option<Row> {
        let is_chunked = reply.headers().contains_key(header::TRANSFER_ENCODING);
        let mut data = Vec::new();
        while data.len() < ERROR_BODY_LIMIT
            && let Some(frame) = reply.frame().await
        {
            match frame {
                Ok(frame) => data.extend_from_slice(frame.data_ref().map_or(&[], |chunk| chunk)),
                // Python takes a body that is shorter than its length as it is.
                Err(error) if !is_chunked && self.failure(&error) == Failure::Other => break,
                Err(_) => return None,
            }
        }
        data.truncate(ERROR_BODY_LIMIT);
        py::json_loads_bytes(&data).ok().and_then(object_of)
    }
}

/// `str(error)` of an `IncompleteRead`
fn incomplete_text(read: usize, length: Option<usize>) -> String {
    let rest = length.map_or_else(String::new, |length| format!(", {} more expected", length.saturating_sub(read)));
    format!("IncompleteRead({read} bytes read{rest})")
}

fn io_error(error: &hyper::Error) -> Option<&io::Error> {
    let mut source = error.source();
    while let Some(error) = source {
        if let Some(error) = error.downcast_ref::<io::Error>() {
            return Some(error);
        }
        source = error.source();
    }
    None
}

#[derive(Default)]
struct Steps {
    limit: Mutex<Option<Duration>>,
    /// The socket took the complete request.
    is_sent: AtomicBool,
    /// The engine has sent something.
    has_data: AtomicBool,
    /// What the engine sent, up to the end of the first line
    first_line: Mutex<Vec<u8>>,
}

impl Steps {
    fn limit(&self) -> MutexGuard<'_, Option<Duration>> {
        self.limit.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn first_line(&self) -> MutexGuard<'_, Vec<u8>> {
        self.first_line.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take_first_line(&self, data: &[u8]) {
        let mut line = self.first_line();
        if !line.ends_with(b"\n") {
            line.extend(data.split_inclusive(|byte| *byte == b'\n').next().unwrap_or_default());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestState {
    Waiting,
    Started,
    Sent,
}

/// A stream whose request and whose reads each fail at the time limit, and that reads nothing before the request is sent.
struct TimedStream {
    stream: TcpStream,
    steps: Arc<Steps>,
    deadline: Pin<Box<Sleep>>,
    request: RequestState,
}

impl TimedStream {
    fn timed<T>(&mut self, context: &mut Context, step: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        let Some(limit) = *self.steps.limit() else { return step };
        if step.is_ready() && self.request == RequestState::Sent {
            self.deadline.as_mut().reset(Instant::now() + limit);
        }
        // The poll after a reset also wakes a read that already waits.
        match self.deadline.as_mut().poll(context) {
            Poll::Ready(()) if step.is_pending() => Poll::Ready(Err(io::ErrorKind::TimedOut.into())),
            _ => step,
        }
    }
}

impl AsyncRead for TimedStream {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context, buffer: &mut ReadBuf) -> Poll<io::Result<()>> {
        if self.request != RequestState::Sent {
            // `poll_flush` wakes the task.
            return Poll::Pending;
        }
        let before = buffer.filled().len();
        let step = Pin::new(&mut self.stream).poll_read(context, buffer);
        self.steps.take_first_line(&buffer.filled()[before..]);
        if !buffer.filled().is_empty() {
            self.steps.has_data.store(true, Ordering::Relaxed);
        }
        self.timed(context, step)
    }
}

impl AsyncWrite for TimedStream {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context, data: &[u8]) -> Poll<io::Result<usize>> {
        let step = Pin::new(&mut self.stream).poll_write(context, data);
        if self.request == RequestState::Waiting {
            self.request = RequestState::Started;
        }
        self.timed(context, step)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context) -> Poll<io::Result<()>> {
        // hyper flushes the stream when its buffer is empty, and a request with a `Full` body goes into the buffer as a whole.
        if self.request == RequestState::Started {
            self.request = RequestState::Sent;
            self.steps.is_sent.store(true, Ordering::Relaxed);
            context.waker().wake_by_ref();
        }
        let step = Pin::new(&mut self.stream).poll_flush(context);
        self.timed(context, step)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}
