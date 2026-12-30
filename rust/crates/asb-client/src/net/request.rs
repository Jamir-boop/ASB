//! The HTTP requests of the board and the tray to the engine on this PC, and the text of each failure.
//!
//! No proxy, and one connection for each request.

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Read};
use std::sync::{LazyLock, PoisonError, RwLock};
use std::time::Duration;

use flate2::read::GzDecoder;
use http_body_util::{BodyExt, Full};
use hyper::Response;
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::TcpStream;

pub use hyper::Method;

use crate::logic::chat_rules::{CHAT_FAILED, CHAT_NONE, MESSAGE_FAILED, ROUTE_NOT_AVAILABLE};
use crate::logic::layout_file;
use crate::logic::machine_text::is_machine_name;
use crate::logic::py;
use crate::logic::row::{Row, RowRead};

pub const ACTIVITY_NO_ENGINE: &str = "The ASB engine does not answer.\nStart it in a terminal:";
pub const ACTIVITY_ENGINE_COMMAND: &str = "asb engine start";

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

/// The data; `null` when it did not change
impl From<Reply> for Value {
    fn from(reply: Reply) -> Self {
        if let Reply::Data(data) = reply { data.into() } else { Self::Null }
    }
}

/// The token that the engine asks for on the routes that change something. A board that a person starts has it from the environment, else it comes
/// with the engine address.
static SOURCE_TOKEN: LazyLock<RwLock<String>> =
    LazyLock::new(|| RwLock::new(token_text(std::env::var_os("ASB_SOURCE_TOKEN"))));

/// A token with other bytes than UTF-8 keeps a character that no header can have, so a request with it fails here.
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
    /// In place of the time limit of the route
    pub limit: Option<Duration>,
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
        Self { base, route, method, body: Body::Json(None), headers: &[], limit: None }
    }

    pub fn send(&self, etag: Option<&mut Option<String>>) -> Result<Reply, RequestError> {
        self.send_with_token(&source_token(), etag)
    }

    /// The body of a good reply as it is, for data that goes to a file.
    pub fn send_bytes(&self) -> Result<Vec<u8>, RequestError> {
        let target = Target::new(self.route, &self.method);
        let headers = self.header_map(&target, &source_token(), None);
        let reply = headers.and_then(|headers| self.exchange(&target, headers));
        reply.map(|(data, _)| data).map_err(|failure| RequestError { text: target.failure_text(&failure) })
    }

    /// [`Request::send`] with another token than the one of this process.
    pub fn send_with_token(&self, token: &str, etag: Option<&mut Option<String>>) -> Result<Reply, RequestError> {
        let target = Target::new(self.route, &self.method);
        let known_tag = etag.as_ref().and_then(|etag| etag.as_deref());
        let headers = self.header_map(&target, token, known_tag);
        let is_conditional = headers.as_ref().is_ok_and(|headers| headers.contains_key(header::IF_NONE_MATCH));
        let reply = headers.and_then(|headers| self.exchange(&target, headers)).and_then(|(data, tag)| {
            let row = object_of(&data).filter(|row| target.success_key().is_none_or(|key| row.truthy(key)));
            Ok((row.ok_or(Failure::Other)?, tag))
        });
        let failure = match reply {
            Ok((reply, tag)) => {
                if let Some(etag) = etag {
                    *etag = tag;
                }
                return Ok(Reply::Data(reply));
            }
            Err(Failure::Status(304, _)) if is_conditional => return Ok(Reply::NotModified),
            Err(failure) => failure,
        };
        Err(RequestError { text: target.failure_text(&failure) })
    }

    /// The time limit of the complete request, with its reply.
    pub fn time_limit(&self) -> Duration {
        self.limit.unwrap_or_else(|| Target::new(self.route, &self.method).time_limit())
    }

    fn header_map(&self, target: &Target, token: &str, etag: Option<&str>) -> Result<HeaderMap, Failure> {
        let mut headers = HeaderMap::new();
        let mut set = |name: &str, value: &str| {
            let name = HeaderName::try_from(name).map_err(|_| Failure::Other)?;
            headers.insert(name, HeaderValue::from_str(value).map_err(|_| Failure::Other)?);
            Ok::<_, Failure>(())
        };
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

    fn body(&self) -> Bytes {
        match self.body {
            Body::Bytes(bytes) => Bytes::copy_from_slice(bytes),
            Body::Json(value) => match value.filter(|value| py::truthy(value)) {
                None => Bytes::from_static(b"{}"),
                Some(value) => value.to_string().into(),
            },
        }
    }

    /// The body of a good reply, and its tag.
    fn exchange(&self, target: &Target, headers: HeaderMap) -> Result<(Vec<u8>, Option<String>), Failure> {
        let host = self.base.strip_prefix("http://").ok_or(Failure::Other)?;
        let body = if target.is_post { self.body() } else { Bytes::new() };
        let request = hyper::Request::builder().method(&self.method).uri(self.route).header(header::HOST, host);
        let mut request = request.body(Full::new(body)).map_err(|_| Failure::Other)?;
        request.headers_mut().extend(headers);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(Failure::of_io)?;
        let reply = runtime.block_on(async {
            let steps = async {
                let (head, body) = send_request(host, request).await?.into_parts();
                Ok((head, body.collect().await.map(|body| body.to_bytes())))
            };
            let timed_out = |_| Err(Failure::System("timed out".into()));
            tokio::time::timeout(self.time_limit(), steps).await.unwrap_or_else(timed_out)
        });
        let (head, data) = reply?;
        if !head.status.is_success() {
            return Err(Failure::Status(head.status.as_u16(), data.ok().and_then(|data| object_of(&data))));
        }
        let mut data = Vec::from(data.map_err(|_| Failure::Other)?);
        // The engine compresses the session list for a client that asks.
        if head.headers.get(header::CONTENT_ENCODING).is_some_and(|encoding| encoding == "gzip") {
            let mut text = Vec::new();
            GzDecoder::new(&data[..]).read_to_end(&mut text).map_err(|_| Failure::Other)?;
            data = text;
        }
        let tag = head.headers.get(header::ETAG).and_then(|tag| tag.to_str().ok());
        Ok((data, tag.map(str::to_owned)))
    }
}

/// Sends the request one time over its own connection, which ends with the tokio runtime. `host` is `<address>:<port>`.
pub(super) async fn send_request(
    host: &str,
    request: hyper::Request<Full<Bytes>>,
) -> Result<Response<Incoming>, Failure> {
    let stream = TcpStream::connect(host).await.map_err(Failure::of_io)?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(Failure::of_connection)?;
    // Its error also comes to the request or to the body.
    tokio::spawn(connection);
    sender.send_request(request).await.map_err(Failure::of_connection)
}

fn object_of(data: &[u8]) -> Option<Row> {
    match py::json_of_bytes(data) {
        Some(Value::Object(row)) => Some(row),
        _ => None,
    }
}

/// Why a request failed.
#[derive(Debug)]
pub(super) enum Failure {
    /// The reply has another status than 2xx, and maybe an object as its body.
    Status(u16, Option<Row>),
    /// No reply because of the system or the time limit, with its reason.
    System(String),
    /// The reply, or a value of the request, is not valid.
    Other,
}

impl Failure {
    fn of_io(error: io::Error) -> Self {
        Self::System(layout_file::system_text(&error))
    }

    fn of_connection(error: hyper::Error) -> Self {
        match error.source().and_then(|source| source.downcast_ref::<io::Error>()) {
            Some(error) => Self::System(layout_file::system_text(error)),
            None if error.is_incomplete_message() || error.is_canceled() => Self::System(error.to_string()),
            None => Self::Other,
        }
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
