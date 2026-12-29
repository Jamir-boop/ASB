//! What the machine group gets from the other parts of the engine: the gateway, the server, the updater, the relay, the requests to the members, and
//! the timers. The gateway and the server come after the group is made, so each of them can be absent.

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::limits::MAX_MEMBER_REPLY_BYTES;
use asb_core::machine_group::{PairedPhone, object, text, text_of};
use asb_core::row::Row;
use asb_core::usage::buckets::Period;
use hyper::body::Bytes;
use tokio_rustls::rustls::ClientConfig;

use super::GroupError;
use super::version::UpdateStatus;
use crate::HttpError;
use crate::board_sync::BoardReply;
use crate::gateway::{Device, Gateway, OptionalRoute, PeerReply, TextReply};
use crate::http::tls::pinned_client;
use crate::http::{Address, ClientError, ClientReply, KeptConnections, MemberCall, request_member};
use crate::usage::{LocalFuture, Timer};

/// The certificate of this machine for the requests to the members.
#[derive(Clone, Debug)]
pub struct GroupTls {
    pub fingerprint: String,
    /// The error is the text for a key that makes no connection: each request fails with it, and the group itself runs.
    pub client: Result<Arc<ClientConfig>, String>,
}

/// Where the members reach this machine now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    /// Phone access runs.
    pub is_running: bool,
    /// The addresses with a listener, also with the one that serves only the members.
    pub listening: Vec<Address>,
    pub port: u16,
}

/// The phone gateway (`status`, `credentials`, `identity`, `devices`, `refreshPeerListener`, and the switches).
pub trait GroupGateway {
    fn network(&self) -> LocalFuture<Result<Network, HttpError>>;
    fn credentials(&self) -> LocalFuture<Result<GroupTls, HttpError>>;
    /// The machine ID, or empty with no certificate.
    fn identity(&self) -> LocalFuture<String>;
    /// The phones that are paired with this machine.
    fn devices(&self) -> LocalFuture<Result<Vec<PairedPhone>, HttpError>>;
    fn refresh_peer_listener(&self) -> LocalFuture<Result<(), HttpError>>;
    fn answer_ready(&self) -> bool;
    fn approve_ready(&self) -> bool;
    fn send_text_ready(&self) -> bool;
    fn message_ready(&self) -> bool;
    fn files_ready(&self) -> bool;
}

impl From<&Device> for PairedPhone {
    fn from(device: &Device) -> Self {
        Self { id: device.id.clone(), name: device.name.clone(), token_hash: device.token_sha256.clone() }
    }
}

impl GroupGateway for Gateway {
    fn network(&self) -> LocalFuture<Result<Network, HttpError>> {
        let gateway = self.clone();
        Box::pin(async move {
            let status = gateway.status().await?;
            let address =
                |item: crate::gateway::Listening| Address { kind: item.kind.name().into(), address: item.address };
            Ok(Network {
                is_running: status.running,
                listening: status.listening.into_iter().map(address).collect(),
                port: status.port,
            })
        })
    }

    fn credentials(&self) -> LocalFuture<Result<GroupTls, HttpError>> {
        let gateway = self.clone();
        Box::pin(async move {
            let own = gateway.credentials().await?;
            let client =
                own.identity().and_then(|identity| pinned_client(Some(&identity)).map_err(|error| error.to_string()));
            Ok(GroupTls { fingerprint: own.fingerprint, client })
        })
    }

    fn identity(&self) -> LocalFuture<String> {
        let gateway = self.clone();
        Box::pin(async move { gateway.identity().await })
    }

    fn devices(&self) -> LocalFuture<Result<Vec<PairedPhone>, HttpError>> {
        let gateway = self.clone();
        Box::pin(async move { Ok(gateway.devices().await?.iter().map(|device| (&**device).into()).collect()) })
    }

    fn refresh_peer_listener(&self) -> LocalFuture<Result<(), HttpError>> {
        let gateway = self.clone();
        Box::pin(async move { gateway.refresh_peer_listener().await })
    }

    fn answer_ready(&self) -> bool {
        self.answer_ready()
    }

    fn approve_ready(&self) -> bool {
        self.approve_ready()
    }

    fn send_text_ready(&self) -> bool {
        self.send_text_ready()
    }

    fn message_ready(&self) -> bool {
        self.message_ready()
    }

    fn files_ready(&self) -> bool {
        self.files_ready()
    }
}

/// The phone of a request that comes through another machine (contract P2b §1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerDevice {
    pub id: String,
    pub name: Units,
}

impl PeerDevice {
    pub fn to_json(&self) -> Lossless {
        object([("id", text(&self.id)), ("name", self.name.clone().into())])
    }

    /// Exactly `{ id, name }`, the `answerDevice` rules: a string name of at most 256 code points with no control character.
    pub(super) fn read(value: &Lossless) -> Option<Self> {
        let Some(Lossless::String(name)) = value.get("name") else { return None };
        let id = text_of(value.get("id"))?;
        let is_id_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
        let shown = name.to_string_lossy();
        let is_valid = asb_core::machine_group::has_fields(value, &["id", "name"])
            && (1..=64).contains(&id.len())
            && id.bytes().all(is_id_byte)
            && shown.chars().count() <= 256
            && !shown.contains(char::is_control);
        is_valid.then(|| Self { id, name: name.clone() })
    }
}

/// A chat page of a local row for another machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberChat {
    pub thread_id: String,
    pub tools: bool,
    pub before: Option<String>,
    pub limit: Option<u32>,
}

/// A message for a local row from another machine. The server checks the ID and the text, which can be no text here.
#[derive(Clone, Debug, PartialEq)]
pub struct MemberMessage {
    pub thread_id: String,
    pub message_id: Option<Lossless>,
    pub text: Option<Lossless>,
    /// The IDs of the files that the member uploaded here, not checked yet.
    pub files: Option<Lossless>,
    pub device: PeerDevice,
    /// The owner of the files: the certificate of the member and the phone.
    pub file_device_id: Option<String>,
    /// The board of the member sends, not a phone.
    pub is_from_board: bool,
}

pub type Reply = LocalFuture<Result<PeerReply, HttpError>>;

/// The server of the board. A function that a server does not have keeps its default, which is what 1.26.0 does without it.
pub trait GroupServer {
    /// The list of the board is current after this (`dashboardForRequest`). With `force` it makes a scan. The scan calls `MachineGroup::merge`.
    fn dashboard(&self, force: bool) -> LocalFuture<Result<(), HttpError>>;
    /// A phone was here in the last minute.
    fn phone_approval_recently_seen(&self) -> LocalFuture<bool> {
        Box::pin(async { false })
    }
    fn has_open_phone_requests(&self) -> bool {
        false
    }
    /// A session that ASB started with no window runs.
    fn has_running_wake(&self) -> bool {
        false
    }
    /// The open requests of a local row now: the approval first, then the question.
    fn open_requests(&self, _row: &Row) -> Vec<Lossless> {
        Vec::new()
    }
    /// `None`: the question is closed.
    fn answer_local_thread(&self, _thread_id: &str, _answer: Lossless, _device: Option<PeerDevice>) -> Option<Reply> {
        None
    }
    /// `None`: there is no such route.
    fn chat_member(&self, _chat: MemberChat) -> Option<Reply> {
        None
    }
    /// `None`: there is no such route.
    fn message_member(&self, _message: MemberMessage) -> Option<Reply> {
        None
    }
    /// The JSON text of the local activity records. `None`: there is no such route.
    fn activity_member(&self, _period: Period) -> LocalFuture<Result<Option<String>, HttpError>> {
        Box::pin(async { Ok(None) })
    }

    /// `boardSync.pull(machineId)`. The work goes on when its caller goes away.
    fn board_pull(&self, _machine_id: &str) -> LocalFuture<()> {
        Box::pin(async {})
    }
    fn board_resume(&self) -> LocalFuture<()> {
        Box::pin(async {})
    }
    /// `None`: there is no such route.
    fn board_peer_push(&self, _value: Lossless, _caller_id: &str) -> Option<LocalFuture<BoardReply>> {
        None
    }
    fn board_peer_pull(&self, _since_ms: i64) -> Option<LocalFuture<BoardReply>> {
        None
    }
}

/// The package of a member: the body of its reply.
pub type FetchPackage = LocalFuture<Result<Lossless, GroupError>>;

/// The updater of this install. An error with the status 500 has no text for the user.
pub trait GroupUpdater {
    /// Why this install cannot update itself; empty when it can.
    fn refusal(&self) -> String;
    fn state(&self) -> LocalFuture<UpdateStatus>;
    /// Gets the package, saves it, and starts the update. One update runs at a time. The package is asked for only after the first checks.
    fn start(&self, fetch_package: FetchPackage) -> LocalFuture<Result<(), GroupError>>;
    /// The automatic update tried this build already.
    fn tried(&self, build: &str) -> LocalFuture<bool>;
    fn mark_tried(&self, build: &str) -> LocalFuture<Result<(), HttpError>>;
    /// The reply of `GET /peer/v1/package`. The query can name the system of the caller.
    fn package(&self, query: Vec<(String, String)>) -> LocalFuture<Result<TextReply, HttpError>>;
}

/// The member routes of the message relay and of the server (`peers`, `deliver`, `resolveExact`, `deliverExact`, and `bridge`).
pub trait RelayRoutes {
    /// Only for `Bridge`, `ResolveExact`, and `DeliverExact`.
    fn has(&self, route: OptionalRoute) -> bool;
    fn peers(&self) -> Reply;
    fn deliver(&self, value: Option<Lossless>, caller: String) -> Reply;
    fn bridge(&self) -> Reply;
    fn resolve_exact(&self, value: Option<Lossless>, caller: String) -> Reply;
    fn deliver_exact(&self, value: Option<Lossless>, caller: String) -> Reply;
}

/// The body of a request to a member.
#[derive(Clone, Debug, PartialEq)]
pub enum PeerBody {
    Json(Lossless),
    File(Vec<u8>),
}

/// A request to a member (`peerRequest`).
#[derive(Clone, Debug)]
pub struct PeerCall {
    pub addresses: Vec<Address>,
    pub port: u16,
    /// The pin of the member.
    pub fingerprint: String,
    pub path: String,
    pub method: &'static str,
    pub body: Option<PeerBody>,
    pub headers: Vec<(&'static str, String)>,
    /// Empty for none.
    pub etag: String,
    pub tls: GroupTls,
    pub timeout: Duration,
    /// The address that worked last, or empty.
    pub last_address: String,
    pub max_bytes: usize,
}

impl PeerCall {
    /// A GET with the usual limits.
    pub fn new(addresses: Vec<Address>, port: u16, fingerprint: &str, path: &str, tls: GroupTls) -> Self {
        Self {
            addresses,
            port,
            fingerprint: fingerprint.to_owned(),
            path: path.to_owned(),
            method: "GET",
            body: None,
            headers: Vec::new(),
            etag: String::new(),
            tls,
            timeout: Duration::from_millis(4_000),
            last_address: String::new(),
            max_bytes: MAX_MEMBER_REPLY_BYTES,
        }
    }

    pub fn post(self, body: Lossless) -> Self {
        Self { method: "POST", body: Some(PeerBody::Json(body)), ..self }
    }
}

/// Sends the requests to the members.
pub trait MemberClient {
    fn request(&self, call: PeerCall) -> LocalFuture<Result<ClientReply, ClientError>>;
    /// Closes the kept connections of the member with this pin (`closePeerAgents`).
    fn close(&self, fingerprint: &str);
}

/// The kept connections belong to the one certificate of this machine.
#[derive(Default)]
pub struct NetworkClient(KeptConnections);

impl MemberClient for NetworkClient {
    fn request(&self, call: PeerCall) -> LocalFuture<Result<ClientReply, ClientError>> {
        let kept = self.0.clone();
        Box::pin(async move {
            let no_key = |message| ClientError { code: String::new(), message, handed_off: false };
            let config = call.tls.client.map_err(no_key)?;
            let body = call.body.map(|body| match body {
                PeerBody::Json(value) => (Bytes::from(js::stringify_lossless(&value)), "application/json"),
                PeerBody::File(data) => (Bytes::from(data), "application/octet-stream"),
            });
            let call = MemberCall {
                addresses: &call.addresses,
                port: call.port.into(),
                fingerprint: &call.fingerprint,
                config,
                method: call.method,
                path: &call.path,
                body,
                headers: call.headers,
                etag: &call.etag,
                timeout: call.timeout,
                last_address: &call.last_address,
                max_bytes: call.max_bytes,
            };
            request_member(&kept, &call).await
        })
    }

    fn close(&self, fingerprint: &str) {
        self.0.close(fingerprint);
    }
}

/// `setTimeout` of the pollers. The timer ends when the result goes away.
pub trait Timers {
    fn set(&self, delay_ms: u64, run: Box<dyn FnOnce()>) -> Box<dyn Any>;
}

/// The timers of the program.
pub struct SystemTimers;

impl Timers for SystemTimers {
    fn set(&self, delay_ms: u64, run: Box<dyn FnOnce()>) -> Box<dyn Any> {
        Box::new(Timer::new(Duration::from_millis(delay_ms), run))
    }
}
