//! The member routes of the machine group.

use std::rc::Rc;

use asb_core::js::{Lossless, Units};
use asb_core::limits::BOARD_SYNC_MAX_BYTES;
use asb_core::phone_files::{FILE_IN_FLIGHT, INVALID_FILE, MAX_FILE_BYTES, PhoneFileError};
use asb_core::usage::buckets::Period;
use serde_json::{Value, json};

use super::proxy::Exchange;
use super::routes::{BodyFault, NO_ROUTE, Query, activity_period, chat_query, is_time, is_valid_answer, json_of};
use super::settings::{has_fields, text_of};
use super::{Gateway, blocking, read_file_body};
use crate::HttpError;
use crate::http::{Request, tls};
use crate::usage::LocalFuture;

const NOT_IN_GROUP: &str = "This machine is not in the group.";

/// A status and a body that is not JSON text yet.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerReply {
    pub status: u16,
    pub body: Lossless,
}

impl PeerReply {
    pub fn new(status: u16, body: Value) -> Self {
        Self { status, body: body.into() }
    }
}

/// A long reply as JSON text. The gateway adds the `vary` header, the tag, and gzip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextReply {
    pub status: u16,
    /// Empty for none.
    pub etag: String,
    pub body: String,
}

/// A phone of the group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupPhone {
    pub device_id: String,
    pub name: Units,
    pub token_hash: String,
}

/// An engine of the group, as the phone hello lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupEngine {
    pub machine_id: String,
    pub name: String,
    pub port: u16,
    pub fingerprint: String,
    /// The list of `{ kind, address }`, with the order of the keys that the group has.
    pub addresses: Lossless,
}

impl GroupEngine {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "machineId": self.machine_id, "name": self.name, "port": self.port, "fingerprint": self.fingerprint,
            "addresses": self.addresses.to_value(),
        })
    }
}

/// The checked query of the member chat route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatRequest {
    pub thread_id: String,
    pub tools: bool,
    pub before: Option<String>,
    pub limit: Option<u32>,
    /// The board of a member asks, not a phone.
    pub board: bool,
}

/// The routes that exist only when the engine has their function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionalRoute {
    Bridge,
    Activity,
    Chat,
    /// Also the files of a message.
    Message,
    Answer,
    Package,
    Update,
    ResolveExact,
    DeliverExact,
    /// The pull and the push.
    Board,
}

type Answer<T> = LocalFuture<Result<T, HttpError>>;

fn no_route<T: 'static>() -> Answer<T> {
    Box::pin(async { Err(HttpError::new(404, NO_ROUTE)) })
}

/// What the machine group gives to the gateway: `peer` of `createPhoneGateway`. `caller` is the fingerprint of the client certificate.
///
/// An `Err` is a 500 with a fixed text. A reply with the status 401 counts for the throttle, and only its `error` goes to the member. `value` is the
/// JSON body, or `None` for a body that is no JSON. A function of an `OptionalRoute` runs only when `has` says that it is there.
pub trait PeerRoutes {
    fn has(&self, route: OptionalRoute) -> bool;
    fn is_member(&self, caller: &str) -> bool;
    fn is_removed(&self, caller: &str) -> bool;
    fn phones(&self) -> Vec<GroupPhone>;
    fn engines(&self) -> Vec<GroupEngine>;

    /// The query of a hello: the network of the caller now. Its error changes nothing.
    fn seen(&self, _caller: String, _query: Vec<(String, String)>) -> LocalFuture<()> {
        Box::pin(async {})
    }
    fn hello(&self) -> Answer<Lossless>;
    fn group(&self) -> Answer<Lossless>;
    fn sessions(&self, if_none_match: Option<String>) -> Answer<TextReply>;
    fn peers(&self) -> Answer<PeerReply>;
    /// The value has the four keys, and `code` and `name` are texts.
    fn join(&self, value: Lossless, caller: String) -> Answer<PeerReply>;
    fn leave(&self, caller: String) -> Answer<PeerReply>;
    fn deliver(&self, value: Option<Lossless>, caller: String) -> Answer<PeerReply>;

    fn bridge(&self) -> Answer<PeerReply> {
        no_route()
    }
    fn activity(&self, _period: Period) -> Answer<TextReply> {
        no_route()
    }
    fn chat(&self, _request: ChatRequest) -> Answer<PeerReply> {
        no_route()
    }
    fn message(&self, _value: Option<Lossless>, _caller: String) -> Answer<PeerReply> {
        no_route()
    }
    /// Its `answer` has a valid form.
    fn answer(&self, _value: Lossless) -> Answer<PeerReply> {
        no_route()
    }
    /// The query can name the system of the caller.
    fn package(&self, _query: Vec<(String, String)>) -> Answer<TextReply> {
        no_route()
    }
    fn update(&self, _caller: String) -> Answer<PeerReply> {
        no_route()
    }
    fn resolve_exact(&self, _value: Option<Lossless>, _caller: String) -> Answer<PeerReply> {
        no_route()
    }
    fn deliver_exact(&self, _value: Option<Lossless>, _caller: String) -> Answer<PeerReply> {
        no_route()
    }
    fn board(&self, _value: Option<Lossless>, _caller: String) -> Answer<PeerReply> {
        no_route()
    }
    fn board_pull(&self, _since_ms: i64, _caller: String) -> Answer<PeerReply> {
        no_route()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PeerRoute {
    Join,
    Hello,
    Group,
    Sessions,
    Leave,
    Peers,
    Deliver,
    Bridge,
    Activity,
    Chat,
    Message,
    Files,
    Answer,
    Package,
    Update,
    ResolveExact,
    DeliverExact,
    Board,
}

impl PeerRoute {
    fn of(path: &str) -> Option<(Self, Option<OptionalRoute>)> {
        use OptionalRoute as Needs;
        Some(match path.strip_prefix("/peer/")? {
            "v1/join" => (Self::Join, None),
            "v1/hello" => (Self::Hello, None),
            "v1/group" => (Self::Group, None),
            "v1/sessions" => (Self::Sessions, None),
            "v1/leave" => (Self::Leave, None),
            "v1/peers" => (Self::Peers, None),
            "v1/deliver" => (Self::Deliver, None),
            "v1/bridge" => (Self::Bridge, Some(Needs::Bridge)),
            "v1/activity" => (Self::Activity, Some(Needs::Activity)),
            "v1/chat" => (Self::Chat, Some(Needs::Chat)),
            "v1/message" => (Self::Message, Some(Needs::Message)),
            "v1/files" => (Self::Files, Some(Needs::Message)),
            "v1/answer" => (Self::Answer, Some(Needs::Answer)),
            "v1/package" => (Self::Package, Some(Needs::Package)),
            "v1/update" => (Self::Update, Some(Needs::Update)),
            "v2/resolve-session" => (Self::ResolveExact, Some(Needs::ResolveExact)),
            "v2/deliver" => (Self::DeliverExact, Some(Needs::DeliverExact)),
            "v2/board" => (Self::Board, Some(Needs::Board)),
            _ => return None,
        })
    }

    /// The method that a request must have. The board route takes a pull (GET) and a push (POST).
    fn method(self, asked: &str) -> &'static str {
        match self {
            Self::Board if asked == "GET" => "GET",
            Self::Join
            | Self::Leave
            | Self::Deliver
            | Self::Answer
            | Self::Message
            | Self::Files
            | Self::Update
            | Self::ResolveExact
            | Self::DeliverExact
            | Self::Board => "POST",
            _ => "GET",
        }
    }

    fn body_limit(self) -> usize {
        match self {
            // A relayed message can be 1 MiB of text.
            Self::Deliver | Self::DeliverExact => 2 * 1024 * 1024,
            Self::Board => BOARD_SYNC_MAX_BYTES,
            _ => 64 * 1024,
        }
    }
}

/// How a member route ends.
enum End {
    Json(PeerReply),
    Text(TextReply),
    Refused(u16, &'static str),
}

impl From<PeerReply> for End {
    fn from(reply: PeerReply) -> Self {
        Self::Json(reply)
    }
}

impl From<TextReply> for End {
    fn from(reply: TextReply) -> Self {
        Self::Text(reply)
    }
}

impl From<Lossless> for End {
    fn from(body: Lossless) -> Self {
        Self::Json(PeerReply { status: 200, body })
    }
}

impl Gateway {
    /// The member route of a path. Without its function in the engine it is no route.
    pub(super) fn peer_route(&self, path: &str) -> Option<(Rc<dyn PeerRoutes>, PeerRoute)> {
        let peer = self.peer()?;
        let (route, needs) = PeerRoute::of(path)?;
        needs.is_none_or(|needs| peer.has(needs)).then(|| (peer.clone(), route))
    }

    /// Only `join` takes a certificate that is not a member's.
    pub(super) async fn handle_peer(
        &self,
        peer: Rc<dyn PeerRoutes>,
        route: PeerRoute,
        mut request: Request,
        query: Vec<(String, String)>,
        exchange: Exchange,
        generation: u64,
    ) {
        let method = route.method(&request.method);
        if request.method != method {
            return exchange.refuse_method(if route == PeerRoute::Board { "GET, POST" } else { method });
        }
        let caller = request.peer.certificate.as_deref().map(tls::fingerprint);
        // A removed machine learns it from a member; this reply does not count toward the throttle.
        if route != PeerRoute::Join && caller.as_ref().is_some_and(|caller| peer.is_removed(caller)) {
            return exchange.refuse(410, "This machine was removed from the group.");
        }
        let caller = caller.filter(|caller| route == PeerRoute::Join || peer.is_member(caller));
        let Some(caller) = caller else { return exchange.refuse(401, NOT_IN_GROUP) };
        if route == PeerRoute::Files {
            return self.receive_file(&*peer, exchange, &mut request, &caller, generation).await;
        }
        let body = if method == "POST" {
            match self.read_body(&mut request, route.body_limit()).await {
                Ok(body) => Some(body),
                Err(fault) => return exchange.refuse_body(fault),
            }
        } else {
            None
        };
        if exchange.is_over(generation) {
            return exchange.response.destroy();
        }
        let value = body.as_deref().and_then(json_of);
        let end = peer_answer(&*peer, route, method, value, &query, caller, exchange.if_none_match()).await;
        if exchange.response.is_closed() {
            return exchange.response.destroy();
        }
        match end {
            Ok(End::Text(TextReply { status, etag, body })) => exchange.tagged(status, &etag, body).await,
            Ok(End::Json(PeerReply { status: 401, body })) => {
                let error = text_of(body.get("error")).map(Units::to_string_lossy).unwrap_or_default();
                exchange.refuse(401, &error);
            }
            Ok(End::Json(PeerReply { status, body })) => drop(exchange.json(status, &body)),
            Ok(End::Refused(status, message)) => exchange.refuse(status, message),
            Err(HttpError { status_code: 408, message, .. }) => exchange.refuse(408, &message),
            Err(HttpError { status_code: 413, .. }) => exchange.refuse_body(BodyFault::TooLarge),
            Err(_) => exchange.refuse(500, "ASB cannot answer."),
        }
    }

    /// A file for a message that a phone sends through a member.
    async fn receive_file(
        &self,
        peer: &dyn PeerRoutes,
        exchange: Exchange,
        request: &mut Request,
        caller: &str,
        generation: u64,
    ) {
        if !self.files_ready() {
            return exchange.refuse(404, NO_ROUTE);
        }
        let is_id_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
        let id = request.header("x-asb-phone-device-id");
        let id = id.filter(|id| (1..=64).contains(&id.len()) && id.bytes().all(is_id_byte));
        let Some(id) = id else { return exchange.refuse(400, INVALID_FILE) };
        let device_id = format!("{caller}:{id}");
        let Some(_upload) = self.begin_upload(&device_id) else { return exchange.refuse(409, FILE_IN_FLIGHT) };
        let file = match read_file_body(request, self.options().upload_limit, MAX_FILE_BYTES).await {
            Ok(file) => file,
            Err(refusal) => return exchange.refuse_if_open(refusal.status, refusal.message),
        };
        if exchange.is_over(generation) {
            return exchange.response.destroy();
        }
        if !peer.is_member(caller) {
            return exchange.refuse(401, NOT_IN_GROUP);
        }
        if !self.files_ready() {
            return exchange.refuse(404, NO_ROUTE);
        }
        let files = self.files().clone();
        let (status, body) = match blocking(move || files.receive(&device_id, &file.name, &file.data)).await {
            Ok(own) => (200, json!({ "fileId": own.file_id, "name": own.name, "size": own.size })),
            Err(PhoneFileError::Refused(refusal)) => (refusal.status, json!({ "error": refusal.message })),
            Err(PhoneFileError::Io(_)) => return exchange.refuse_if_open(500, INVALID_FILE),
        };
        exchange.json(status, &body.into());
    }
}

/// Checks what the gateway knows about the query and the body, and asks the group.
async fn peer_answer(
    peer: &dyn PeerRoutes,
    route: PeerRoute,
    method: &str,
    value: Option<Lossless>,
    query: &Query,
    caller: String,
    if_none_match: Option<String>,
) -> Result<End, HttpError> {
    const INVALID_QUERY: End = End::Refused(400, "Invalid query.");
    let get = |name: &str| query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
    let is_empty = value.as_ref().is_some_and(|value| has_fields(value, &[]));
    Ok(match route {
        PeerRoute::Join => {
            let is_valid = |value: &Lossless| {
                has_fields(value, &["code", "name", "addresses", "port"])
                    && text_of(value.get("code")).is_some()
                    && text_of(value.get("name")).is_some()
            };
            match value.filter(is_valid) {
                Some(value) => peer.join(value, caller).await?.into(),
                None => End::Refused(400, "Invalid join request."),
            }
        }
        PeerRoute::Leave if !is_empty => End::Refused(400, "Invalid leave request."),
        PeerRoute::Leave => peer.leave(caller).await?.into(),
        PeerRoute::Update if !is_empty => End::Refused(400, "Invalid update request."),
        PeerRoute::Update => peer.update(caller).await?.into(),
        PeerRoute::Peers => peer.peers().await?.into(),
        PeerRoute::Bridge => peer.bridge().await?.into(),
        PeerRoute::Deliver => peer.deliver(value, caller).await?.into(),
        PeerRoute::Answer => match value.filter(|value| value.get("answer").is_some_and(is_valid_answer)) {
            Some(value) => peer.answer(value).await?.into(),
            None => End::Refused(400, "Invalid answer."),
        },
        // The member checks its own switch and row. The chat query has the same limits as the phone route.
        PeerRoute::Chat => match chat_request(query) {
            Some(request) => peer.chat(request).await?.into(),
            None => INVALID_QUERY,
        },
        // The exact body is the check of the server.
        PeerRoute::Message => peer.message(value, caller).await?.into(),
        PeerRoute::ResolveExact => peer.resolve_exact(value, caller).await?.into(),
        PeerRoute::DeliverExact => peer.deliver_exact(value, caller).await?.into(),
        PeerRoute::Board if method == "POST" => peer.board(value, caller).await?.into(),
        PeerRoute::Board => {
            const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
            let since = match query {
                [(name, value)] if name == "since" && is_time(value) => value.parse().ok(),
                _ => None,
            };
            match since.filter(|since| *since <= MAX_SAFE_INTEGER) {
                Some(since) => peer.board_pull(since, caller).await?.into(),
                None => INVALID_QUERY,
            }
        }
        PeerRoute::Activity => match activity_period(get("period").unwrap_or("7d")) {
            Some(period) => peer.activity(period).await?.into(),
            None => End::Refused(400, "Invalid period."),
        },
        PeerRoute::Package => peer.package(query.to_vec()).await?.into(),
        PeerRoute::Sessions => peer.sessions(if_none_match).await?.into(),
        PeerRoute::Hello => {
            // The hello query carries the caller's current network; an old engine sends none, and a bad one changes nothing.
            peer.seen(caller, query.to_vec()).await;
            peer.hello().await?.into()
        }
        PeerRoute::Group | PeerRoute::Files => peer.group().await?.into(),
    })
}

fn chat_request(query: &Query) -> Option<ChatRequest> {
    let all = |name: &str| -> Vec<&str> {
        query.iter().filter(|(key, _)| key == name).map(|(_, value)| value.as_str()).collect()
    };
    let [thread_id] = *all("threadId") else { return None };
    let board = *all("board") == ["1"];
    let rest: Vec<(String, String)> =
        query.iter().filter(|(name, _)| name != "threadId" && !(board && name == "board")).cloned().collect();
    chat_query(&rest)?;
    let get = |name: &str| rest.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    Some(ChatRequest {
        thread_id: thread_id.to_owned(),
        tools: get("tools").as_deref() == Some("1"),
        before: get("before"),
        limit: get("limit").and_then(|limit| limit.parse().ok()),
        board,
    })
}
