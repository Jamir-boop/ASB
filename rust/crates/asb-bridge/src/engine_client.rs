//! The local ASB engine: its `service.json`, and requests to its loopback routes. macOS has no engine for the Bridge.
//!
//! The HTTP client of `asb_engine` has TLS, limits, and the parser errors of Node.js. This one is only for the engine on `127.0.0.1`: one connection
//! for each request, and no proxy variable has an effect.

use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::path::{is_absolute, join, win32};
use asb_core::platform::{Env, Platform, env_text};
use asb_core::process::pid_alive;
use asb_core::runtime_text::bun::{FETCH_CLOSED, FETCH_REFUSED};
use asb_core::runtime_text::uninterrupted;
use asb_core::safe_file;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1::handshake;
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use indexmap::IndexMap;
use serde_json::json;
use tokio::net::TcpSocket;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::abort::{AbortSignal, timed_out};
use crate::outbound::reference_schema;
use crate::platform::{owned_json, parse_json, private_directory, user_id};
use crate::zod::{self, Field, NumberRule, Schema, TextRule, list_of, number_of, pattern, text_of, units_of};

const MAX_REPLY_BYTES: usize = 1024 * 1024;
/// The status of a reply that is not 200. `approval` ends its wait for it.
#[derive(Debug)]
pub(crate) struct HttpStatus(u16);

impl fmt::Display for HttpStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "The ASB engine answered HTTP {}", self.0)
    }
}

impl std::error::Error for HttpStatus {}

/// The record of a running engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineRuntime {
    pub pid: u32,
    pub port: u16,
    pub source_token: String,
}

/// `service.json`
pub static RUNTIME: LazyLock<Schema> = LazyLock::new(|| {
    let whole = |least, most| Schema::Number(vec![NumberRule::Int, least, NumberRule::Max(most)]);
    Schema::Strict(vec![
        ("pid", Field::Needed(whole(NumberRule::Positive, 2_147_483_647.0))),
        ("port", Field::Needed(whole(NumberRule::Min(1.0), 65_535.0))),
        ("schema", Field::Needed(zod::literal(1))),
        ("sourceToken", Field::Needed(zod::matching("^[a-f0-9]{64}$"))),
    ])
});

/// The rules for `service.json`: a private folder, an own file with mode 0600 and exactly its keys, and a living
/// process. Windows has no modes, but it takes no link.
fn folder_runtime(folder: &str, platform: Platform) -> Option<EngineRuntime> {
    let file = join(&[folder, "service.json"]);
    private_directory(folder, platform).ok()?;
    if !platform.is_windows() {
        let info = uninterrupted(|| std::fs::symlink_metadata(&file)).ok()?;
        if safe_file::mode(&info) & 0o777 != 0o600 {
            return None;
        }
    }
    let runtime = RUNTIME.fit(&owned_json(&file, 4096, platform).ok()?)?;
    let pid = number_of(&runtime, "pid")? as u32;
    pid_alive(pid).then_some(())?;
    Some(EngineRuntime {
        pid,
        port: number_of(&runtime, "port")? as u16,
        source_token: text_of(&runtime, "sourceToken")?,
    })
}

/// The running engine: the first folder whose `service.json` passes the checks.
pub fn engine_runtime(env: &Env, platform: Platform) -> Option<EngineRuntime> {
    let folder = |name| Some(env_text(env, name)).filter(|folder| is_absolute(folder));
    match platform {
        Platform::MacOs => None,
        Platform::Windows => {
            let data = env_text(env, "LOCALAPPDATA");
            win32::is_absolute(data).then_some(())?;
            folder_runtime(&join(&[data, "asb", "run"]), platform)
        }
        Platform::Linux => {
            // The process of an agent can lack XDG_RUNTIME_DIR while the engine has it. An engine without it uses the state folder.
            let own = format!("/run/user/{}", user_id());
            let state = folder("XDG_STATE_HOME")
                .map(str::to_owned)
                .or_else(|| folder("HOME").map(|home| join(&[home, ".local", "state"])));
            folder_runtime(&join(&[folder("XDG_RUNTIME_DIR").unwrap_or(&own), "asb"]), platform)
                .or_else(|| folder_runtime(&join(&[&state?, "asb", "run"]), platform))
        }
    }
}

/// The parts of a request that differ. The default is a GET.
#[derive(Clone, Copy, Default)]
pub struct EngineRequest<'a> {
    pub is_post: bool,
    pub body: Option<&'a Lossless>,
    /// The time for the request and the reply; 12 s for a send of the relay, and 2 s for each other one when it is `None`.
    pub timeout: Option<Duration>,
    pub signal: Option<&'a AbortSignal>,
}

/// The JSON of a 200 reply.
pub async fn engine_request(runtime: &EngineRuntime, route: &str, request: EngineRequest<'_>) -> io::Result<Lossless> {
    let is_send = request.is_post && route == "/api/relay/send";
    let limit = request.timeout.unwrap_or(Duration::from_secs(if is_send { 12 } else { 2 }));
    let aborted = async {
        match request.signal {
            Some(signal) => signal.aborted().await,
            None => std::future::pending().await,
        }
    };
    let (status, bytes) = tokio::select! {
        biased;
        () = aborted => return Err(io::Error::other("The operation was aborted.")),
        reply = timeout(limit, exchange(runtime, route, &request)) => reply.unwrap_or_else(|_| Err(timed_out()))?,
    };
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Err(io::Error::other(format!(
            "UnexpectedRedirect fetching \"http://127.0.0.1:{}{route}\". For more information, pass `verbose: true` in the second argument to fetch()",
            runtime.port
        )));
    }
    if status != 200 {
        return Err(io::Error::other(HttpStatus(status)));
    }
    if bytes.len() > MAX_REPLY_BYTES {
        return Err(io::Error::other("The ASB engine reply is too large"));
    }
    let text = String::from_utf8_lossy(&bytes);
    parse_json(text.strip_prefix('\u{feff}').unwrap_or(&text))
}

pub(crate) async fn exchange(
    runtime: &EngineRuntime,
    route: &str,
    request: &EngineRequest<'_>,
) -> io::Result<(u16, Bytes)> {
    let refused = |_| io::Error::new(io::ErrorKind::ConnectionRefused, FETCH_REFUSED.message);
    let closed = |_| io::Error::new(io::ErrorKind::ConnectionReset, FETCH_CLOSED.message);
    let address = (Ipv4Addr::LOCALHOST, runtime.port).into();
    let socket = TcpSocket::new_v4().map_err(refused)?;
    #[cfg(windows)]
    asb_core::loopback::refuse_at_once(&socket, Ipv4Addr::LOCALHOST.into());
    let stream = socket.connect(address).await.map_err(refused)?;
    let (mut sender, connection) = handshake(TokioIo::new(stream)).await.map_err(closed)?;
    // The end of this scope ends the connection.
    let mut tasks = JoinSet::new();
    tasks.spawn(connection);
    let origin = format!("http://127.0.0.1:{}", runtime.port);
    let body = request.body.map(js::stringify_lossless).unwrap_or_default();
    // The headers of `fetch` in Bun 1.4.2, in its order.
    let mut head = Request::builder().method(if request.is_post { Method::POST } else { Method::GET }).uri(route);
    if request.is_post {
        head = head.header("content-type", "application/json").header("origin", &origin);
    }
    head = head
        .header("x-asb-source-token", &runtime.source_token)
        .header("connection", "keep-alive")
        .header("user-agent", "Bun/1.4.2")
        .header("accept", "*/*")
        .header("host", &origin["http://".len()..])
        // The engine compresses no reply of these routes.
        .header("accept-encoding", "gzip, deflate, br, zstd");
    if request.is_post {
        head = head.header("content-length", body.len());
    }
    let request = head.body(Full::new(Bytes::from(body))).map_err(io::Error::other)?;
    let reply = sender.send_request(request).await.map_err(closed)?;
    let status = reply.status().as_u16();
    // `redirect: 'error'` does not read the body.
    let is_redirect = matches!(status, 301 | 302 | 303 | 307 | 308);
    let bytes = if is_redirect { Bytes::new() } else { reply.collect().await.map_err(closed)?.to_bytes() };
    Ok((status, bytes))
}

/// An entry of `/api/relay/remote-peers`
pub static REMOTE_PEER: LazyLock<Schema> = LazyLock::new(|| {
    let name = |most| Field::Needed(Schema::Text(vec![TextRule::Min(1), TextRule::Max(most)]));
    Schema::Object(vec![
        ("machineId", Field::Needed(zod::matching("^[a-f0-9]{16}$"))),
        ("machineName", name(64)),
        ("online", Field::Needed(zod::literal(true))),
        ("sessionId", Field::Needed(zod::uuid())),
        ("name", name(128)),
        ("agent", Field::Needed(zod::one_of(&["claude", "codex"]))),
        ("status", Field::Needed(Schema::Text(vec![TextRule::Max(32)]))),
    ])
});

/// A session on another machine of the group. The texts that an agent sees keep a lone surrogate.
#[derive(Clone, Debug, PartialEq)]
pub struct RemotePeer {
    pub machine_id: String,
    pub machine_name: Units,
    pub session_id: String,
    pub name: Units,
    /// `claude` or `codex`
    pub agent: String,
    pub status: Units,
}

impl RemotePeer {
    pub fn parse(value: &Lossless) -> Option<Self> {
        let peer = REMOTE_PEER.fit(value)?;
        Some(Self {
            machine_id: text_of(&peer, "machineId")?,
            machine_name: units_of(&peer, "machineName")?.clone(),
            session_id: text_of(&peer, "sessionId")?,
            name: units_of(&peer, "name")?.clone(),
            agent: text_of(&peer, "agent")?,
            status: units_of(&peer, "status")?.clone(),
        })
    }
}

/// The first 256 good entries of the sessions on the other machines of the group.
pub async fn remote_peers(runtime: &EngineRuntime) -> io::Result<Vec<RemotePeer>> {
    static REPLY: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![("peers", Field::Needed(Schema::List(Schema::Unknown.into(), None, None)))])
    });
    let reply = engine_request(runtime, "/api/relay/remote-peers", EngineRequest::default()).await?;
    let reply = REPLY.parse(Some(&reply))?;
    Ok(list_of(&reply, "peers").iter().filter_map(RemotePeer::parse).take(256).collect())
}

/// How `send_message` reaches a listed session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListedReference {
    /// The compact form with the full one, or only the full form.
    Reference { reference: String, full_reference: Option<String> },
    /// The code of the reason.
    Unavailable(String),
}

/// Exactly one of `reference` (with an optional `compactReference`) and `referenceUnavailable`, and no other key.
fn list_item(is_remote: bool) -> Schema {
    let keys = |more: Vec<(&'static str, Field)>| {
        let machine = is_remote.then(|| ("machineId", Field::Needed(zod::matching("^[a-f0-9]{16}$"))));
        let session = ("sessionId", Field::Needed(zod::uuid()));
        Schema::Strict(machine.into_iter().chain([session]).chain(more).collect())
    };
    let reason = Schema::Text(vec![TextRule::Max(64), TextRule::Pattern(pattern("^[a-z][a-z-]*$"))]);
    Schema::Union(vec![
        keys(vec![
            ("reference", Field::Needed(reference_schema())),
            ("compactReference", Field::Optional(zod::matching(r"^asb:[0-9a-f]{4}\/[a-z2-7]{8}$"))),
        ]),
        keys(vec![("referenceUnavailable", Field::Needed(reason))]),
    ])
}

/// The items of the two lists of `/api/agent/list-references`
pub static LOCAL_ITEM: LazyLock<Schema> = LazyLock::new(|| list_item(false));
pub static REMOTE_ITEM: LazyLock<Schema> = LazyLock::new(|| list_item(true));

/// The reference of each listed session, or the reason why it has none. The key is `<session>`, or `<machine>:<session>` for another machine. Of each
/// list only the first 256 items count, and a wrong item is skipped. Each error gives an empty map, so a list also works without the engine.
pub async fn list_references(
    runtime: &EngineRuntime,
    caller_session_id: &str,
    config_dir: &str,
) -> IndexMap<String, ListedReference> {
    static REPLY: LazyLock<Schema> = LazyLock::new(|| {
        let list = || Field::Needed(Schema::List(Schema::Unknown.into(), None, None));
        Schema::Strict(vec![
            ("apiVersion", Field::Needed(zod::literal(1))),
            ("ok", Field::Needed(zod::literal(true))),
            ("pid", Field::Needed(zod::positive_int())),
            ("local", list()),
            ("remote", list()),
        ])
    });
    let mut body = json!({ "caller": { "runtimeSessionId": caller_session_id, "configDir": config_dir },
        "hostCheck": true, "compact": true });
    if cfg!(windows) {
        // The engine binds a Windows target only for a Bridge that proves the pipe server before each write.
        body["pipeProof"] = true.into();
    }
    let body = body.into();
    let request = EngineRequest { is_post: true, body: Some(&body), ..EngineRequest::default() };
    let mut found = IndexMap::new();
    let reply = engine_request(runtime, "/api/agent/list-references", request).await.ok();
    let Some(reply) = reply.and_then(|reply| REPLY.fit(&reply)) else { return found };
    if number_of(&reply, "pid") != Some(f64::from(runtime.pid)) {
        return found;
    }
    for (list, schema) in [("local", &LOCAL_ITEM), ("remote", &REMOTE_ITEM)] {
        for item in list_of(&reply, list).iter().take(256).filter_map(|item| schema.fit(item)) {
            let text = |key| text_of(&item, key);
            let machine = text("machineId").map_or_else(String::new, |machine| format!("{machine}:"));
            let value = match (text("reference"), text("compactReference")) {
                (Some(full), Some(compact)) => {
                    ListedReference::Reference { reference: compact, full_reference: Some(full) }
                }
                (Some(reference), None) => ListedReference::Reference { reference, full_reference: None },
                _ => ListedReference::Unavailable(text("referenceUnavailable").unwrap_or_default()),
            };
            found.insert(format!("{machine}{}", text("sessionId").unwrap_or_default()), value);
        }
    }
    found
}
