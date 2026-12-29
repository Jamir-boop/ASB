//! The routes, and the checks of each request before its route runs.

use std::rc::Rc;

use asb_core::js::{self, Lossless};
use asb_core::local_http::{BodyError, DEFAULT_BODY_LIMIT};
use asb_core::machine_group::{object, text};
use serde_json::Value;

use crate::gateway::PeerReply;
use crate::http::{JsonError, Reply, Request, RequestUrl, Response, Sent};

use super::Inner;

const NO_ROUTE: &str = "Route is not available in ASB.";
const POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'";

/// The body of a reply and the headers of its route. The route has its request; the server adds the headers that come before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Answer {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    /// `sendJson` with a text that is JSON already.
    pub fn json_text(status: u16, body: impl Into<Vec<u8>>) -> Self {
        let headers = vec![("content-type", "application/json; charset=utf-8".to_owned())];
        Self { status, headers, body: body.into() }
    }

    pub fn json(status: u16, body: &Value) -> Self {
        Self::json_text(status, js::stringify(body))
    }

    pub fn lossless(status: u16, body: &Lossless) -> Self {
        Self::json_text(status, js::stringify_lossless(body))
    }

    pub fn error(status: u16, message: &str) -> Self {
        Self::lossless(status, &object([("error", text(message))]))
    }

    /// The 500 of a failed scan or open, with the text of its error.
    pub fn failed(message: &str, detail: &str) -> Self {
        Self::lossless(500, &object([("error", text(message)), ("detail", text(detail))]))
    }

    pub fn thread_not_found() -> Self {
        Self::error(404, "Thread not found")
    }

    pub fn no_route() -> Self {
        Self::error(404, NO_ROUTE)
    }
}

impl From<PeerReply> for Answer {
    fn from(reply: PeerReply) -> Self {
        Self::lossless(reply.status, &reply.body)
    }
}

/// The status of an error of `readBody`. Nobody gets the reply to a body that did not come to its end.
pub(super) fn status_of(error: &JsonError) -> u16 {
    match error {
        JsonError::Body(BodyError::TooLarge) => 413,
        JsonError::Body(BodyError::Syntax(_)) => 400,
        JsonError::Aborted => 500,
    }
}

/// A request that passed the checks.
pub(super) struct Exchange {
    pub request: Request,
    pub url: RequestUrl,
    response: Response,
    headers: Vec<(&'static str, &'static str)>,
}

impl Exchange {
    /// The body as JSON, with the usual limit.
    pub async fn body(&mut self) -> Result<Lossless, JsonError> {
        self.body_of(DEFAULT_BODY_LIMIT).await
    }

    pub async fn body_of(&mut self, limit: usize) -> Result<Lossless, JsonError> {
        self.request.body.json_lossless(limit).await
    }

    /// The client left.
    pub async fn closed(&self) {
        self.response.closed().await;
    }

    fn no_store(&mut self) {
        self.headers.push(("cache-control", "no-store"));
    }

    /// The start of a reply: the headers of the server come first. A header of the route takes the place of one with the same name.
    fn reply(&self, status: u16) -> Reply {
        self.headers.iter().fold(Reply::new(status), |reply, &(name, value)| reply.header(name, value))
    }

    fn send(self, answer: Answer) -> Sent {
        let start = self.reply(answer.status);
        let reply = answer.headers.iter().fold(start, |reply, (name, value)| reply.header(name, value));
        self.response.send(reply.chunked(answer.body))
    }

    /// What an event stream needs: the query, and the start of its reply.
    pub fn into_stream(self) -> (RequestUrl, Response, Reply) {
        let head = self.reply(200);
        (self.url, self.response, head)
    }
}

/// What a row action does: the last part of its path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowAction {
    MarkUnread,
    MarkRead,
    Pin,
    Unpin,
    MovePin,
    DiscardResult,
    KeepResult,
    DrawerIn,
    DrawerOut,
    Mute,
    Unmute,
}

impl RowAction {
    fn of(name: &str) -> Option<Self> {
        Some(match name {
            "mark-unread" => Self::MarkUnread,
            "mark-read" => Self::MarkRead,
            "pin" => Self::Pin,
            "unpin" => Self::Unpin,
            "move-pin" => Self::MovePin,
            "discard-result" => Self::DiscardResult,
            "keep-result" => Self::KeepResult,
            "drawer-in" => Self::DrawerIn,
            "drawer-out" => Self::DrawerOut,
            "mute" => Self::Mute,
            "unmute" => Self::Unmute,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GroupAction {
    Invite,
    Join,
    Remove,
    Leave,
    Settings,
    Update,
}

/// The IDs in a path keep their percent codes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Dashboard,
    Events,
    Inbox,
    Panel,
    ActivityMessages,
    ActivityThread,
    ActivityUsage,
    UsageExport,
    UsageImport,
    UsageBackup,
    UsageBackupSettings,
    UsageBackupNow,
    EngineStop,
    ShowWindow,
    Bridge,
    BridgeInstall,
    SendMember,
    /// `is_claude` is the path of the Claude client of an older version.
    Wait {
        is_claude: bool,
    },
    Poll(String),
    OpenSession,
    ResolveSession,
    ResolveBound,
    ListReferences,
    AgentStatus,
    AgentUi,
    Phone,
    Service,
    PhoneFiles,
    PhoneSettings,
    PhonePairing,
    PhoneFilesDelete,
    PhoneRevoke(String),
    PhonePermissions(String),
    GroupStatus,
    Group(GroupAction),
    RelayHomes,
    RelayPeers,
    RelaySend,
    RelayReceipt,
    Palette,
    Sources,
    SaveSource,
    RemoveSource(String),
    UnreadSetting,
    Row(String, RowAction),
    Open(String),
    Chat(String),
    Answer(String),
    Message(String),
    Files,
}

pub(super) fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9'))
}

/// `/^[a-z0-9][a-z0-9-]{0,79}$/`
pub(super) fn is_source_id(text: &str) -> bool {
    let is_part = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    (1..=80).contains(&text.len()) && !text.starts_with('-') && text.bytes().all(is_part)
}

impl Route {
    /// The route of a path, when the engine gives its function.
    fn find(path: &str, method: &str, server: &Inner) -> Option<Self> {
        let options = &server.options;
        let parts: Vec<&str> = path.strip_prefix("/api/")?.split('/').collect();
        let only = |has: bool, route: Self| has.then_some(route);
        let (has_group, has_relay) = (options.group.is_some(), options.relay.is_some());
        let (has_bridge, has_agent) = (options.bridge.is_some(), options.agent.is_some());
        let (has_phone, has_messages) = (options.phone.is_some(), options.messages.is_some());
        let has_files = || options.phone.as_ref().is_some_and(|phone| phone.files().is_some());
        let (has_usage, has_backup) = (options.usage.is_some(), options.usage_backup.is_some());
        let (has_requests, has_sources) = (options.requests.is_some(), options.sources.is_some());
        match *parts.as_slice() {
            ["dashboard"] => Some(Self::Dashboard),
            ["events"] => Some(Self::Events),
            ["connector", "inbox"] => Some(Self::Inbox),
            ["panel"] => only(options.panel_machines.is_some(), Self::Panel),
            ["activity", "messages"] => only(has_messages, Self::ActivityMessages),
            ["activity", "thread"] => only(has_messages, Self::ActivityThread),
            ["activity", "usage"] => only(has_usage, Self::ActivityUsage),
            ["usage", "export"] => only(has_usage, Self::UsageExport),
            ["usage", "import"] => only(has_usage, Self::UsageImport),
            ["usage", "backup"] => only(has_backup, Self::UsageBackup),
            ["usage", "backup", "settings"] => only(has_backup, Self::UsageBackupSettings),
            ["usage", "backup", "now"] => only(has_backup, Self::UsageBackupNow),
            ["engine", "stop"] => only(options.on_stop.is_some(), Self::EngineStop),
            ["engine", "show-window"] => Some(Self::ShowWindow),
            ["bridge"] => only(has_bridge, Self::Bridge),
            ["bridge", "install"] => only(has_bridge, Self::BridgeInstall),
            ["agent", "send-member"] => only(has_agent, Self::SendMember),
            ["agent", "open-session"] => only(has_agent, Self::OpenSession),
            ["agent", "resolve-session"] => only(has_agent, Self::ResolveSession),
            ["agent", "resolve-bound"] => only(has_agent, Self::ResolveBound),
            ["agent", "list-references"] => only(has_agent, Self::ListReferences),
            ["agent", "status"] => Some(Self::AgentStatus),
            ["agent", "ui"] => Some(Self::AgentUi),
            ["agent", "wait"] => only(has_requests, Self::Wait { is_claude: false }),
            // This one stays for the Claude client of the last version.
            ["agent", "claude-wait"] => only(has_requests, Self::Wait { is_claude: true }),
            ["agent", "wait" | "claude-wait", id] if is_hex(id, 32) => only(has_requests, Self::Poll(id.to_owned())),
            ["phone"] => only(has_phone, Self::Phone),
            ["service"] => only(has_phone, Self::Service),
            ["phone", "files"] => only(has_files(), Self::PhoneFiles),
            ["phone", "files", "delete"] => only(has_files(), Self::PhoneFilesDelete),
            ["phone", "settings"] => only(has_phone, Self::PhoneSettings),
            ["phone", "pairing"] => only(has_phone, Self::PhonePairing),
            ["phone", "devices", id, "revoke"] if is_hex(id, 12) => only(has_phone, Self::PhoneRevoke(id.to_owned())),
            ["phone", "devices", id, "permissions"] if is_hex(id, 12) => {
                only(has_phone, Self::PhonePermissions(id.to_owned()))
            }
            ["group"] => only(has_group, Self::GroupStatus),
            ["group", action] => {
                let action = match action {
                    "invite" => GroupAction::Invite,
                    "join" => GroupAction::Join,
                    "remove" => GroupAction::Remove,
                    "leave" => GroupAction::Leave,
                    "settings" => GroupAction::Settings,
                    "update" => GroupAction::Update,
                    _ => return None,
                };
                only(has_group, Self::Group(action))
            }
            ["relay", "homes"] => only(has_relay, Self::RelayHomes),
            ["relay", "remote-peers"] => only(has_relay, Self::RelayPeers),
            ["relay", "send"] => only(has_relay, Self::RelaySend),
            ["relay", "receipt"] => only(has_relay, Self::RelayReceipt),
            ["palette"] => Some(Self::Palette),
            ["sources"] => only(has_sources, if method == "GET" { Self::Sources } else { Self::SaveSource }),
            ["sources", id, "remove"] if is_source_id(id) => only(has_sources, Self::RemoveSource(id.to_owned())),
            ["settings", "unread"] => Some(Self::UnreadSetting),
            ["files"] => only(has_files(), Self::Files),
            ["threads", id, action] if !id.is_empty() => match action {
                "open" => Some(Self::Open(id.to_owned())),
                // The path is ASCII, so its bytes are the characters of the baseline.
                "chat" => only(id.len() <= 512, Self::Chat(id.to_owned())),
                "answer" => only(has_requests, Self::Answer(id.to_owned())),
                // Its switch is checked in the handler.
                "message" => Some(Self::Message(id.to_owned())),
                _ => RowAction::of(action).map(|action| Self::Row(id.to_owned(), action)),
            },
            _ => None,
        }
    }

    /// A route that only reads takes GET, and the others take POST with the origin of ASB.
    fn is_read(&self) -> bool {
        matches!(
            self,
            Self::Dashboard
                | Self::Events
                | Self::Inbox
                | Self::Panel
                | Self::ActivityMessages
                | Self::ActivityThread
                | Self::ActivityUsage
                | Self::UsageExport
                | Self::UsageBackup
                | Self::Bridge
                | Self::AgentStatus
                | Self::Phone
                | Self::Service
                | Self::PhoneFiles
                | Self::GroupStatus
                | Self::RelayHomes
                | Self::RelayPeers
                | Self::Sources
                | Self::Chat(_)
        )
    }

    fn is_backup(&self) -> bool {
        matches!(self, Self::UsageBackup | Self::UsageBackupSettings | Self::UsageBackupNow)
    }

    /// The replies of the route have `Cache-Control: no-store`. The dashboard and the event stream set their own.
    fn is_never_stored(&self) -> bool {
        !matches!(
            self,
            Self::Dashboard
                | Self::Events
                | Self::Palette
                | Self::Sources
                | Self::SaveSource
                | Self::RemoveSource(_)
                | Self::UnreadSetting
                | Self::Row(..)
                | Self::Open(_)
        )
    }
}

impl Inner {
    pub(super) async fn serve(self: Rc<Self>, request: Request, response: Response) {
        let url = RequestUrl::parse(&request.target, "http://127.0.0.1");
        let has_url = url.is_some();
        let url = url.unwrap_or_else(|| RequestUrl { path: String::new(), query: Vec::new() });
        let mut exchange = Exchange { request, url, response, headers: Vec::new() };
        let route = if has_url { self.check(&mut exchange) } else { Err(Answer::error(400, "Invalid request URL.")) };
        let route = match route {
            Ok(route) => route,
            Err(refusal) => {
                exchange.send(refusal);
                return;
            }
        };
        if route == Route::Events {
            return self.events(exchange);
        }
        let answer = self.answer(route.clone(), &mut exchange).await;
        let is_stop = route == Route::EngineStop && answer.status == 200;
        let sent = exchange.send(answer);
        if is_stop && let Some(on_stop) = &self.options.on_stop {
            // The reply goes out before the engine closes its connections.
            sent.done().await;
            on_stop();
        }
    }

    /// The checks in the order of 1.26.0. Only a request that passes gets the security headers.
    fn check(&self, exchange: &mut Exchange) -> Result<Route, Answer> {
        let request = &exchange.request;
        let host = format!("127.0.0.1:{}", self.port());
        if request.header("host").as_deref() != Some(&host) {
            return Err(Answer::error(403, "Use the local ASB address."));
        }
        let route = Route::find(&exchange.url.path, &request.method, self).ok_or_else(Answer::no_route)?;
        let is_read = route.is_read();
        let allowed = if is_read { "GET" } else { "POST" };
        let (method, origin) = (request.method.clone(), request.header("origin"));
        let site = request.header("sec-fetch-site");
        if route.is_backup() {
            exchange.no_store();
        }
        if method != allowed {
            let headers = vec![("allow", allowed.to_owned())];
            return Err(Answer { status: 405, headers, body: "Method not allowed".into() });
        }
        let is_own = origin.as_ref().is_some_and(|origin| *origin == format!("http://{host}"));
        let is_same_site = matches!(site.as_deref(), None | Some("same-origin"));
        if !is_read && !(is_own && is_same_site) {
            return Err(Answer::error(403, "Use session actions from ASB."));
        }
        if is_read && !((is_own || origin.is_none()) && (is_same_site || site.as_deref() == Some("none"))) {
            return Err(Answer::error(403, "Use the local ASB API."));
        }
        exchange.headers.extend([
            ("x-content-type-options", "nosniff"),
            ("cross-origin-resource-policy", "same-origin"),
            ("content-security-policy", POLICY),
        ]);
        if route.is_never_stored() {
            exchange.no_store();
        }
        Ok(route)
    }

    /// `false` for a request without the token of the engine. With no token in the engine, each request is good.
    pub(super) fn is_token_allowed(&self, request: &Request) -> bool {
        let expected = self.options.source_token.as_bytes();
        let given = request.header("x-asb-source-token").unwrap_or_default();
        // In constant time: `timingSafeEqual`.
        let is_same = given.len() == expected.len()
            && given.bytes().zip(expected).fold(0, |difference, (a, b)| difference | (a ^ b)) == 0;
        expected.is_empty() || is_same
    }

    /// The strict rule: an engine with no token refuses each request.
    pub(super) fn has_token(&self, request: &Request) -> bool {
        !self.options.source_token.is_empty() && self.is_token_allowed(request)
    }

    async fn answer(self: &Rc<Self>, route: Route, exchange: &mut Exchange) -> Answer {
        match route {
            // `serve` answers it.
            Route::Events => Answer::no_route(),
            Route::Dashboard => self.dashboard(exchange).await,
            Route::Inbox => self.connector_inbox().await,
            Route::Panel => self.panel().await,
            Route::ActivityMessages => self.activity_messages(exchange).await,
            Route::ActivityThread => self.activity_thread(exchange).await,
            Route::ActivityUsage => self.activity_usage(exchange).await,
            Route::UsageExport => self.usage_export(exchange).await,
            Route::UsageImport => self.usage_import(exchange).await,
            Route::UsageBackup => self.usage_backup(exchange).await,
            Route::UsageBackupSettings => self.usage_backup_settings(exchange).await,
            Route::UsageBackupNow => self.usage_backup_now(exchange).await,
            Route::EngineStop => self.engine_stop(exchange).await,
            Route::ShowWindow => self.show_window(exchange).await,
            Route::Bridge => self.bridge(exchange).await,
            Route::BridgeInstall => self.bridge_install(exchange).await,
            Route::SendMember => self.send_member(exchange).await,
            Route::Wait { is_claude } => self.open_request(exchange, is_claude).await,
            Route::Poll(id) => self.wait_for_answer(exchange, &id).await,
            Route::OpenSession => self.resolve_session(exchange, true).await,
            Route::ResolveSession => self.resolve_session(exchange, false).await,
            Route::ResolveBound => self.resolve_bound(exchange).await,
            Route::ListReferences => self.list_references(exchange).await,
            Route::AgentStatus => self.agent_status(exchange).await,
            Route::AgentUi => self.agent_ui(exchange).await,
            Route::Phone
            | Route::Service
            | Route::PhoneFiles
            | Route::PhoneSettings
            | Route::PhonePairing
            | Route::PhoneFilesDelete
            | Route::PhoneRevoke(_)
            | Route::PhonePermissions(_) => self.phone_settings(exchange, &route).await,
            Route::GroupStatus => self.group(exchange, None).await,
            Route::Group(action) => self.group(exchange, Some(action)).await,
            Route::RelayHomes | Route::RelayPeers | Route::RelaySend | Route::RelayReceipt => {
                self.relay(exchange, &route).await
            }
            Route::Palette => self.palette(exchange).await,
            Route::Sources => self.sources(None).await,
            Route::SaveSource => self.change_source(exchange, None).await,
            Route::RemoveSource(id) => self.change_source(exchange, Some(id)).await,
            Route::UnreadSetting => self.unread_setting(exchange).await,
            Route::Row(id, action) => self.row_action(exchange, &id, action).await,
            Route::Open(id) => self.open(exchange, &id).await,
            Route::Chat(id) => self.chat(exchange, &id).await,
            Route::Answer(id) => self.answer_thread(exchange, &id).await,
            Route::Message(id) => self.message(exchange, &id).await,
            Route::Files => self.upload(exchange).await,
        }
    }
}
