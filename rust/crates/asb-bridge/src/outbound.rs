//! The outbound socket of a receiver, next to its inbox: each process of this user can ask the receiver to send frames in its name.

use std::cell::Cell;
use std::future::poll_fn;
use std::io;
use std::pin::pin;
use std::rc::Rc;
use std::sync::LazyLock;
use std::task::Poll;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::path::join;
use asb_core::platform::Platform;
use asb_core::platform_paths::strip_windows_verbatim_path;
use asb_core::runtime_text::uninterrupted;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use crate::bridge::object;
use crate::peer::{
    Frame, FrameKind, Peer, PeerProcess, SendError, SendOptions, SendRefused, auth_line, authorized, find_peer_process,
    frame_schema, only_one, peer_address, peer_key, peers, send_frames, supports_phone_input,
};
use crate::platform::{check_socket, outbox_path, parse_json};
use crate::sockets::{Lines, READ_BYTES, Server, ServerConnection, call_error, connect, drain};
use crate::zod::{self, Field, NumberRule, Schema, TextRule, list_of, number_of, pattern, text_of, units_of};

/// A connection with no data for this time ends.
const IDLE: Duration = Duration::from_secs(15);
const CONNECT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
#[cfg(windows)]
const MAX_REPLY_BYTES: usize = 64 * 1024;

/// The live target of one exact send, from the engine route `/api/agent/resolve-bound`.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    pub registry_home: String,
    pub runtime_session_id: String,
    pub pid: f64,
    pub proc_start: String,
    pub messaging_socket_path: String,
    pub msg_id: String,
    pub expires_at_ms: f64,
    pub host_session_id: Option<String>,
}

fn some_text() -> Schema {
    Schema::Text(vec![TextRule::Min(1)])
}

/// `bindingSchema`
pub fn binding_schema() -> Schema {
    const HOST_SESSION: &str = "^local_[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$";
    Schema::Strict(vec![
        ("registryHome", Field::Needed(some_text())),
        ("runtimeSessionId", Field::Needed(zod::uuid())),
        ("pid", Field::Needed(zod::positive_int())),
        ("procStart", Field::Needed(some_text())),
        ("messagingSocketPath", Field::Needed(some_text())),
        ("msgId", Field::Needed(zod::uuid())),
        ("expiresAtMs", Field::Needed(Schema::Number(vec![NumberRule::Int, NumberRule::Min(0.0)]))),
        ("hostSessionId", Field::Optional(zod::matching(HOST_SESSION))),
    ])
}

impl Binding {
    pub fn parse(value: &Lossless) -> Option<Self> {
        static BINDING: LazyLock<Schema> = LazyLock::new(binding_schema);
        Self::from_checked(&BINDING.fit(value)?)
    }

    /// The binding in a value that `binding_schema` gave.
    pub fn from_checked(value: &Lossless) -> Option<Self> {
        Some(Self {
            registry_home: text_of(value, "registryHome")?,
            runtime_session_id: text_of(value, "runtimeSessionId")?,
            pid: number_of(value, "pid")?,
            proc_start: text_of(value, "procStart")?,
            messaging_socket_path: text_of(value, "messagingSocketPath")?,
            msg_id: text_of(value, "msgId")?,
            expires_at_ms: number_of(value, "expiresAtMs")?,
            host_session_id: text_of(value, "hostSessionId"),
        })
    }

    pub fn to_json(&self) -> Lossless {
        let mut value = json!({ "registryHome": self.registry_home, "runtimeSessionId": self.runtime_session_id,
            "pid": js::number(self.pid), "procStart": self.proc_start, "messagingSocketPath": self.messaging_socket_path,
            "msgId": self.msg_id, "expiresAtMs": js::number(self.expires_at_ms) });
        if let Some(host) = &self.host_session_id {
            value["hostSessionId"] = host.as_str().into();
        }
        value.into()
    }
}

/// The receipt of an exact member send, from the local ASB engine. It names this receiver process.
#[derive(Clone, Debug, PartialEq)]
pub struct ExactReceipt {
    pub runtime_session_id: String,
    pub pid: f64,
    pub proc_start: String,
    pub reference: String,
    pub msg_ids: Vec<String>,
    pub status: String,
    pub status_detail: Option<Units>,
    pub reason: Option<Units>,
    pub drop_reason: Option<Units>,
}

/// `exactReceiptSchema`
pub fn exact_receipt_schema() -> Schema {
    let short = |length| Field::Optional(Schema::Text(vec![TextRule::Max(length)]));
    Schema::Strict(vec![
        ("runtimeSessionId", Field::Needed(zod::uuid())),
        ("pid", Field::Needed(zod::positive_int())),
        ("procStart", Field::Needed(some_text())),
        ("reference", Field::Needed(reference_schema())),
        ("msgIds", Field::Needed(Schema::List(zod::uuid().into(), Some(1), Some(257)))),
        ("status", Field::Needed(zod::one_of(&["held", "denied", "expired", "delivered", "refused", "dropped"]))),
        ("status_detail", short(64)),
        ("reason", short(1000)),
        ("drop_reason", short(64)),
    ])
}

/// `referenceText`: a session reference (`asb:<m>/<h>` or `asb:1/...`) as the engine and `send_message` take it.
pub(crate) fn reference_schema() -> Schema {
    Schema::Text(vec![TextRule::Max(384), TextRule::Pattern(pattern(r"^asb:[\x21-\x7e]+$"))])
}

impl ExactReceipt {
    /// The receipt in a value that `exact_receipt_schema` gave.
    pub fn from_checked(value: &Lossless) -> Option<Self> {
        let texts = |item: &Lossless| match item {
            Lossless::String(text) => Some(text.to_string_lossy()),
            _ => None,
        };
        let units = |key| units_of(value, key).cloned();
        Some(Self {
            runtime_session_id: text_of(value, "runtimeSessionId")?,
            pid: number_of(value, "pid")?,
            proc_start: text_of(value, "procStart")?,
            reference: text_of(value, "reference")?,
            msg_ids: list_of(value, "msgIds").iter().filter_map(texts).collect(),
            status: text_of(value, "status")?,
            status_detail: units("status_detail"),
            reason: units("reason"),
            drop_reason: units("drop_reason"),
        })
    }
}

/// The reason why an exact send went to nobody. The engine reads the codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundCode {
    BindingExpired,
    TargetChanged,
    ReceiverStopped,
}

/// The refusal of an exact send.
pub fn refuse(code: BoundCode) -> SendRefused {
    let (code, text) = match code {
        BoundCode::BindingExpired => ("binding-expired", "The time for this send ended before the write."),
        BoundCode::TargetChanged => ("target-changed", "The target session changed after ASB found it."),
        BoundCode::ReceiverStopped => ("receiver-stopped", "The receiver of this task stopped before the write."),
    };
    SendRefused { message: format!("{text} Nothing sent ({code})."), code: Some(code) }
}

/// The first frame has the message ID of the binding, and each frame for a session names the bound one.
fn are_bound_frames(binding: &Binding, frames: &[Option<Frame>]) -> bool {
    let is = |frame: &Frame, key, text: &str| frame.units(key) == Some(&text.into());
    frames.first().is_some_and(|first| first.as_ref().is_some_and(|first| is(first, "msg_id", &binding.msg_id)))
        && frames.iter().all(|frame| {
            frame.as_ref().is_some_and(|frame| {
                is(frame, "session_id", &binding.runtime_session_id)
                    || (frame.is_control() && frame.units("session_id").is_none())
            })
        })
}

/// The one registry row that still has every bound field.
pub fn bound_peer(config_dir: &str, binding: &Binding) -> io::Result<Option<Peer>> {
    let home = uninterrupted(|| std::fs::canonicalize(join(&[config_dir, "sessions"])));
    if !home.is_ok_and(|home| strip_windows_verbatim_path(&home.to_string_lossy()) == binding.registry_home) {
        return Ok(None);
    }
    let rows = peers(config_dir)?.into_iter();
    let peer = only_one(rows.filter(|peer| !peer.is_relay() && peer.session_id == binding.runtime_session_id));
    Ok(peer.filter(|peer| {
        f64::from(peer.pid) == binding.pid
            && peer.proc_start.as_ref() == Some(&binding.proc_start)
            && peer.messaging_socket_path == binding.messaging_socket_path
            && (binding.host_session_id.is_none() || peer.host_session_id == binding.host_session_id)
    }))
}

/// Sends to the bound session only. `Refused` is a proved not-sent; after the handoff to the socket, each other error means that the outcome is not
/// known. `can_write` is the last question to the receiver.
pub async fn send_bound(
    config_dir: &str,
    binding: &Binding,
    frames: &[Lossless],
    can_write: &dyn Fn() -> io::Result<bool>,
) -> Result<bool, SendError> {
    let is_expired = || js::now_ms() as f64 >= binding.expires_at_ms;
    if is_expired() {
        return Err(refuse(BoundCode::BindingExpired).into());
    }
    let parsed = frames.iter().map(Frame::parse).collect::<io::Result<Vec<Option<Frame>>>>()?;
    let is_phone = parsed.iter().flatten().any(|frame| frame.kind == FrameKind::PhoneInput);
    let current_peer = || {
        let peer = bound_peer(config_dir, binding)?;
        io::Result::Ok(peer.filter(|peer| !is_phone || supports_phone_input(peer)))
    };
    let peer = if are_bound_frames(binding, &parsed) { current_peer()? } else { None };
    let peer = peer.ok_or_else(|| refuse(BoundCode::TargetChanged))?;
    let code = Cell::new(Some(BoundCode::TargetChanged));
    // It runs after the connect and before the first byte.
    let last_check = || -> io::Result<bool> {
        let next = if is_expired() {
            Some(BoundCode::BindingExpired)
        } else if current_peer()?.is_none() {
            Some(BoundCode::TargetChanged)
        } else if !can_write()? {
            Some(BoundCode::ReceiverStopped)
        } else {
            None
        };
        code.set(next);
        Ok(next.is_none())
    };
    let options = SendOptions { prove: true, can_write: Some(&last_check), ..SendOptions::default() };
    let sent = send_frames(config_dir, &peer, frames, options).await;
    match (sent, code.get()) {
        (Ok(true), _) => Ok(true),
        (Err(error @ SendError::Refused(_)), _) | (Err(error), None) => Err(error),
        (_, code) => Err(refuse(code.unwrap_or(BoundCode::TargetChanged)).into()),
    }
}

/// What the receiver does for the requests. An error gives the fixed error text to the client.
pub trait OutboundHandlers {
    /// The receiver still sends these frames. It is asked after the connect to the target.
    fn can_write(&self, frames: &[Frame]) -> io::Result<bool>;

    /// A `refresh`, and each good request for a send.
    fn on_request(&self) -> io::Result<()>;

    /// Applies a receipt, and gives the count of the rows.
    fn on_receipt(&self, _receipt: &ExactReceipt) -> io::Result<usize> {
        Ok(0)
    }
}

struct Outbox {
    config_dir: String,
    address: String,
    token: Option<String>,
    handlers: Rc<dyn OutboundHandlers>,
}

/// An open outbound server. It stays open when this value is gone; only `close` ends it.
pub struct OutboundServer(Server);

impl OutboundServer {
    /// Ends the connections, and deletes the socket file. A send that runs goes on.
    pub async fn close(&self) -> io::Result<()> {
        self.0.close().await
    }
}

/// Listens at `path` for the receiver with the inbox `address`. With a token (Windows), the first line must be the `auth` line of its key file.
pub fn outbound_server(
    path: &str,
    config_dir: &str,
    address: &str,
    token: Option<&str>,
    handlers: Rc<dyn OutboundHandlers>,
) -> io::Result<OutboundServer> {
    let token = token.filter(|token| !token.is_empty()).map(str::to_owned);
    let outbox = Outbox { config_dir: config_dir.to_owned(), address: address.to_owned(), token, handlers };
    let outbox = Rc::new(outbox);
    Server::listen(path.to_owned(), move |connection| serve(connection, Rc::clone(&outbox))).map(OutboundServer)
}

async fn serve(connection: ServerConnection, outbox: Rc<Outbox>) {
    let (mut reader, mut writer) = tokio::io::split(connection);
    let mut lines = Lines::default();
    let mut buffer = vec![0; READ_BYTES];
    let mut is_open = outbox.token.is_none();
    // The connection ends, but a complete line that is already here counts.
    let mut is_ended = false;
    let request = loop {
        if let Some(line) = lines.next() {
            let line = parse_json(&line);
            match (&outbox.token, &line) {
                (Some(token), Ok(line)) if !is_open => {
                    if !authorized(line, token) {
                        return;
                    }
                    is_open = true;
                    continue;
                }
                _ => break line,
            }
        }
        if is_ended {
            return;
        }
        let Ok(Ok(count @ 1..)) = timeout(IDLE, reader.read(&mut buffer)).await else { return };
        lines.push(&buffer[..count]);
        is_ended = lines.rest.len() > MAX_REQUEST_BYTES;
    };
    let mut answer = Box::pin(answer(outbox, request));
    // A client that closes its side ends the connection, but an answer that needs no wait comes first.
    let answer = match poll_fn(|context| Poll::Ready(answer.as_mut().poll(context))).await {
        Poll::Ready(answer) => answer,
        Poll::Pending => {
            // Its own task: as in JavaScript, the end of the connection does not stop a send.
            let mut answer = tokio::task::spawn_local(answer);
            let mut deadline = Instant::now() + IDLE;
            loop {
                if is_ended {
                    return;
                }
                tokio::select! {
                    biased;
                    answer = &mut answer => match answer {
                        Ok(answer) => break answer,
                        Err(_) => return,
                    },
                    count = timeout_at(deadline, reader.read(&mut buffer)) => match count {
                        Ok(Ok(count @ 1..)) => {
                            lines.push(&buffer[..count]);
                            is_ended = lines.rest.len() > MAX_REQUEST_BYTES;
                            deadline = Instant::now() + IDLE;
                        }
                        _ => return,
                    },
                }
            }
        }
    };
    if is_ended {
        return;
    }
    let text = format!("{}\n", js::stringify(&answer));
    if writer.write_all(text.as_bytes()).await.is_ok() && writer.shutdown().await.is_ok() {
        let _ = timeout(IDLE, drain(&mut reader)).await;
    }
}

async fn answer(outbox: Rc<Outbox>, request: io::Result<Lossless>) -> serde_json::Value {
    let answer = match request {
        Ok(request) => outbox.answer(&request).await,
        Err(error) => Err(error.into()),
    };
    match answer {
        Ok(answer) => answer,
        Err(SendError::Refused(refused)) => json!({ "refused": refused.message }),
        Err(SendError::Failed(_)) => json!({ "error": "Local send failed; inspect status before retrying" }),
    }
}

impl Outbox {
    async fn answer(&self, request: &Lossless) -> Result<serde_json::Value, SendError> {
        // `requestSchema`: the first form that fits.
        static REQUESTS: LazyLock<[Schema; 4]> = LazyLock::new(|| {
            let frames = || Field::Needed(Schema::List(frame_schema().into(), Some(1), Some(200)));
            [
                Schema::Object(vec![("type", Field::Needed(zod::literal("refresh")))]),
                Schema::Object(vec![
                    ("sessionId", Field::Needed(zod::uuid())),
                    ("socketPath", Field::Needed(zod::text())),
                    ("procStart", Field::Needed(Schema::Nullable(zod::text().into()))),
                    ("frames", frames()),
                ]),
                Schema::Strict(vec![("binding", Field::Needed(binding_schema())), ("frames", frames())]),
                Schema::Strict(vec![("exactReceipt", Field::Needed(exact_receipt_schema()))]),
            ]
        });
        let failed = |text: &str| SendError::from(io::Error::other(text));
        let found = REQUESTS.iter().enumerate().find_map(|(index, schema)| Some((index, schema.fit(request)?)));
        // The text of a refused request is seen nowhere.
        let (index, request) = found.ok_or_else(|| failed("Invalid local send request"))?;
        if index == 0 {
            self.handlers.on_request()?;
            return Ok(json!({ "refreshed": true }));
        }
        if let Some(receipt) = request.get("exactReceipt").and_then(ExactReceipt::from_checked) {
            return Ok(json!({ "applied": self.handlers.on_receipt(&receipt)? }));
        }
        let values = list_of(&request, "frames");
        let frames =
            values.iter().filter_map(|value| Frame::parse(value).transpose()).collect::<io::Result<Vec<_>>>()?;
        let from = Units::from(&*self.address);
        if frames.iter().any(|frame| frame.kind == FrameKind::PhoneInput || frame.units("from") != Some(&from)) {
            return Err(failed("Wrong sending task"));
        }
        let can_write = || self.handlers.can_write(&frames);
        if let Some(binding) = request.get("binding").and_then(Binding::from_checked) {
            self.handlers.on_request()?;
            let written = send_bound(&self.config_dir, &binding, values, &can_write).await?;
            return Ok(json!({ "written": written }));
        }
        // By socket and start time, as the owner finds the target of its own writes: `find_peer` skips the relay rows, which a receipt must reach.
        let address = peer_address(&text_of(&request, "socketPath").unwrap_or_default());
        let peer = find_peer_process(&self.config_dir, &address, text_of(&request, "procStart").as_deref())?;
        if units_of(&request, "sessionId") != Some(&(&*peer.session_id).into()) {
            return Err(failed("Target process changed"));
        }
        // A message to another machine goes through the engine, never to a relay row.
        if peer.is_relay() && !frames.iter().all(Frame::is_control) {
            return Err(
                SendRefused::new("A relay proxy row takes only receipts and idle notices. Nothing sent.").into()
            );
        }
        self.handlers.on_request()?;
        let options = SendOptions { can_write: Some(&can_write), ..SendOptions::default() };
        Ok(json!({ "written": send_frames(&self.config_dir, &peer, values, options).await? }))
    }
}

/// The outcome of a send through the outbox of the receiver.
fn sent(reply: &Lossless) -> Result<bool, SendError> {
    static REPLY: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Union(vec![
            Schema::Object(vec![("written", Field::Needed(Schema::Bool))]),
            Schema::Object(vec![("refused", Field::Needed(zod::text()))]),
        ])
    });
    let reply = REPLY.parse(Some(reply)).map_err(io::Error::from)?;
    match text_of(&reply, "refused") {
        Some(refused) => Err(SendRefused::new(refused).into()),
        None => Ok(reply.get("written") == Some(&Lossless::Bool(true))),
    }
}

/// Asks the receiver of this task to send frames to `peer`.
pub async fn send_via_receiver(
    config_dir: &str,
    receiver: &Peer,
    peer: &Peer,
    frames: &[Lossless],
) -> Result<bool, SendError> {
    let text = |text: &str| Lossless::from(Units::from(text));
    let request = object([
        ("sessionId", text(&peer.session_id)),
        ("socketPath", text(&peer.messaging_socket_path)),
        ("procStart", peer.proc_start.as_deref().map_or(Lossless::Null, text)),
        ("frames", Lossless::Array(frames.to_vec())),
    ]);
    sent(&request_receiver(config_dir, &receiver.process(), &request, None, false).await?)
}

/// Asks the receiver of this task for an exact send. The request has no `sessionId`, so the receiver checks the target only with `bound_peer`.
pub async fn send_bound_via_receiver(
    config_dir: &str,
    receiver: &Peer,
    binding: &Binding,
    frames: &[Lossless],
) -> Result<bool, SendError> {
    let request = object([("binding", binding.to_json()), ("frames", Lossless::Array(frames.to_vec()))]);
    let unsent = || refuse(BoundCode::ReceiverStopped).into();
    sent(&request_receiver(config_dir, &receiver.process(), &request, Some(&unsent), true).await?)
}

/// Tells the receiver that its database changed. An agent sees the text of another reply (`inbox`).
pub async fn refresh_receiver(config_dir: &str, receiver: &Peer) -> Result<(), SendError> {
    static REPLY: LazyLock<Schema> =
        LazyLock::new(|| Schema::Object(vec![("refreshed", Field::Needed(zod::literal(true)))]));
    let request = json!({ "type": "refresh" }).into();
    let reply = request_receiver(config_dir, &receiver.process(), &request, None, false).await?;
    REPLY.parse(Some(&reply)).map_err(io::Error::from)?;
    Ok(())
}

/// The reply of the outbox of a receiver.
///
/// With `unsent`, each fault before the request goes out is this error: it proves that nothing went out. With `prove` on Windows, the request and the
/// reply go only through a pipe whose server is the receiver process.
pub async fn request_receiver(
    config_dir: &str,
    receiver: &PeerProcess<'_>,
    request: &Lossless,
    unsent: Option<&dyn Fn() -> SendError>,
    prove: bool,
) -> Result<Lossless, SendError> {
    let before = |error: io::Error| unsent.map_or_else(|| error.into(), |unsent| unsent());
    let path = outbox_path(receiver.messaging_socket_path, Platform::CURRENT).map_err(before)?;
    let mut text = format!("{}\n", js::stringify_lossless(request));
    if cfg!(windows) {
        if let Some(token) = peer_key(config_dir, receiver).map_err(before)? {
            text = format!("{}\n{text}", auth_line(&token));
        }
    } else {
        check_socket(&path).map_err(before)?;
    }
    #[cfg(windows)]
    if prove {
        use crate::pipe_proof::{System, pipe_proof};
        let start = receiver.proc_start.unwrap_or("");
        let mut pipe = pipe_proof(&path, receiver.pid, start, &Rc::new(System)).map_err(before)?;
        let deadline = Instant::now() + IDLE;
        pipe.write(text.as_bytes(), deadline).await?;
        return Ok(parse_json(&pipe.read_line(MAX_REPLY_BYTES, deadline).await?)?);
    }
    #[cfg(not(windows))]
    let _ = prove;
    let connection = connect(&path, Instant::now() + CONNECT).await.map_err(before)?;
    let (mut reader, mut writer) = tokio::io::split(connection);
    let mut write = pin!(writer.write_all(text.as_bytes()));
    let mut is_written = false;
    let mut deadline = Instant::now() + IDLE;
    let disconnected = || io::Error::other("Local sender disconnected; send outcome may be unknown").into();
    let mut lines = Lines::default();
    let mut buffer = vec![0; READ_BYTES];
    loop {
        if let Some(line) = lines.next() {
            return parse_json(&line).map_err(|_| io::Error::other("Invalid local send request").into());
        }
        if lines.rest.len() > MAX_REQUEST_BYTES {
            return Err(io::Error::other("Local send request too large").into());
        }
        tokio::select! {
            result = &mut write, if !is_written => {
                result.map_err(|error| call_error("write", &error))?;
                is_written = true;
            }
            count = reader.read(&mut buffer) => match count {
                Ok(count @ 1..) => lines.push(&buffer[..count]),
                Err(error) => return Err(call_error("read", &error).into()),
                Ok(0) => return Err(disconnected()),
            },
            // Bun has no limit while a part of the request waits.
            () = sleep_until(deadline), if is_written => return Err(disconnected()),
        }
        deadline = Instant::now() + IDLE;
    }
}
