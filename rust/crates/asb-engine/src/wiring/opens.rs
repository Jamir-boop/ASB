//! The opens of a session: in its app, in a new terminal, and with no window (`openThread`, `resumeRow`, `wakeDesktop`, `openSessionForAgent`, and
//! `resolveSession` of `src/switchboard.mjs`).

use std::io;
use std::time::Duration;

use crate::tasks::{catch_panic, scan_work};
use asb_core::activity::messages::Machine;
use asb_core::claude::registry::is_phone_name;
use asb_core::js::{self, Lossless, Units};
use asb_core::machine_group::{object, text};
use asb_core::mcode::rows::McodeOpenCheck;
use asb_core::opener::OpenError;
use asb_core::path;
use asb_core::platform::Platform;
use asb_core::references::parse_reference;
use asb_core::resume::{ResumeReply, ResumeRow, resume_session};
use asb_core::row::{Row, key};
use asb_core::sources::AppSource;

use super::{Context, Switchboard, claude_home_of};
use crate::binder::BoundIo;
use crate::board_sync::SyncMark;
use crate::open::{OpenRequest, Opened};
use crate::pending::Mark;
use crate::relay::OnDemandSession;
use crate::server::{BoardRow, ResolveRequest};
use crate::snapshot::SharedBoard;
use crate::status::CLAUDE;
use crate::targets::{Refusal, Resolved, TargetIo as _, not_sent_message, resolve_session_reference};
use crate::wake::{WAKE_NOTE, WakeConfig, WakeConfigError, WakePlace, WakeSession};

/// The longest wait of a send for a session that it wakes.
pub const WAKE_WAIT: Duration = Duration::from_secs(20);
const CANNOT_OPEN: &str = "ASB cannot open this session.";
/// Claude Desktop ends an idle session when it has more live ones.
const MAX_LIVE_SESSIONS: usize = 10;

fn refused(message: impl Into<String>) -> ResumeReply {
    ResumeReply::Refused { message: message.into(), code: None }
}

/// The row has all that a resume in a terminal needs.
pub(super) fn is_resumable(row: &Row) -> bool {
    let is_cli = row.text(key::SURFACE) == "cli"
        && ![key::REMOTE, key::REMOTE_CACHE, key::ARCHIVED].iter().any(|key| row.flag(key));
    is_cli
        && match row.text(key::PROVIDER) {
            "codex" | "mcode" => true,
            "antigravity" => !row.flag("isSubagent"),
            "pi" => row.hidden.pi_session_file.as_deref().is_some_and(|file| !file.is_empty()),
            CLAUDE => row.flag(key::CHAT) && !row.hidden.shared_cli,
            _ => false,
        }
}

/// The source still has the folder that the row came from.
fn is_source_of(source: &AppSource, row: &Row) -> bool {
    let source_dir = row.hidden.source_dir.as_deref().unwrap_or_default();
    source.provider() == row.text(key::PROVIDER) && (source_dir.is_empty() || source.data_dir() == source_dir)
}

fn enabled_source<'a>(sources: &'a [AppSource], row: &Row) -> Option<&'a AppSource> {
    sources.iter().find(|source| source.id() == row.text(key::SOURCE_ID) && source.is_enabled())
}

/// `path.resolve` of the Claude folder of a source.
fn profile_dir(source: &AppSource, home: &str) -> String {
    let folder = claude_home_of(source, home);
    path::resolve_here(&folder).unwrap_or(folder)
}

/// A request with the cached rows of its start.
pub(super) struct RequestBoard {
    pub context: Context,
    pub threads: Vec<Row>,
    pub board: SharedBoard,
}

/// The fields of the reply of `open-session` after the first ones.
fn reply_fields(reply: ResumeReply) -> Vec<(&'static str, Lossless)> {
    match reply {
        ResumeReply::Opened => vec![("result", text("opened"))],
        ResumeReply::Live => vec![("result", text("live"))],
        ResumeReply::Refused { message, code } => {
            let code = code.map(|code| ("code", text(code)));
            [("result", text("refused")), ("message", text(&message))].into_iter().chain(code).collect()
        }
    }
}

fn refusal(message: &str, code: Option<&'static str>) -> Vec<(&'static str, Lossless)> {
    reply_fields(ResumeReply::Refused { message: message.to_owned(), code })
}

fn notes(notes: impl IntoIterator<Item = String>) -> (&'static str, Lossless) {
    ("notes", Lossless::Array(notes.into_iter().map(|note| text(&note)).collect()))
}

impl Switchboard {
    pub(super) async fn request_board(&self, board: &SharedBoard) -> io::Result<RequestBoard> {
        let threads = board.borrow().threads.clone();
        Ok(RequestBoard { context: self.context().await?, threads, board: board.clone() })
    }

    /// The source of a local row of the Claude app that the wake config covers. Another profile keeps the open in its app: its history never goes to the
    /// proxy of the wake.
    pub(crate) fn wake_source<'a>(
        &self,
        row: &Row,
        sources: &'a [AppSource],
        config: Option<&WakeConfig>,
    ) -> Option<&'a AppSource> {
        let config = config?;
        let is_app = row.text(key::PROVIDER) == CLAUDE
            && row.text(key::SURFACE) == "app"
            && ![key::REMOTE, key::REMOTE_CACHE, key::ARCHIVED].iter().any(|key| row.flag(key))
            && row.hidden.wake_launch.is_some();
        let source = enabled_source(sources, row).filter(|_| is_app)?;
        let home = &self.options().home;
        (is_source_of(source, row) && profile_dir(source, home) == config.config_dir).then_some(source)
    }

    /// The caller of a live answer sends to the session next, so its hidden process stays.
    fn hold_woken(&self, row: &Row) {
        for id in row.hidden.cli_session_ids.iter().flatten() {
            self.wake().hold(id);
        }
    }

    /// One open at a time for a session, and a few in a minute.
    async fn limited_open(&self, row: &Row, open: impl Future<Output = io::Result<ResumeReply>>) -> ResumeReply {
        let reference = Some(row.text(key::REFERENCE)).filter(|reference| !reference.is_empty());
        match self.0.open_limit.start(reference.unwrap_or(row.text(key::ID)), self.now()) {
            Ok(slot) => {
                let reply = catch_panic(open).await;
                slot.finish(reply.unwrap_or_else(|| Err(io::Error::other("The open stopped."))), self.now())
            }
            Err(busy) => busy,
        }
    }

    /// Starts a closed local row of the Claude app with no window. `None`: the wake config does not cover it. A send (`is_sending`) does not trust the
    /// cached Working state: the wake itself checks for a live process of the session.
    pub(crate) async fn wake_desktop(
        &self,
        row: &Row,
        sources: &[AppSource],
        machine: &Machine,
        is_sending: bool,
    ) -> Option<ResumeReply> {
        let config = match self.wake().config().await {
            Ok(config) => config?,
            Err(WakeConfigError::Unsafe(message)) => return Some(refused(message)),
            Err(WakeConfigError::Io(_)) => return Some(refused("ASB cannot read its wake config.")),
        };
        let source = self.wake_source(row, sources, Some(&config))?;
        let inboxes = self.inboxes(sources, &machine.machine_id, &[row]).await;
        if inboxes.status(row).is_live || (!is_sending && row.text(key::STATE) == "working") {
            self.hold_woken(row);
            return Some(ResumeReply::Live);
        }
        let launch = row.hidden.wake_launch.clone().unwrap_or_default();
        let session = WakeSession {
            external_id: row.text(key::EXTERNAL_ID).to_owned(),
            cwd: row.text(key::CWD).to_owned(),
            cli_session_ids: row.hidden.cli_session_ids.clone().unwrap_or_default(),
            permission_mode: launch.permission_mode,
            model: launch.model,
        };
        let place = WakePlace { app_dir: source.data_dir(), config_dir: profile_dir(source, &self.options().home) };
        // Not started before the limit: a wake starts at its call.
        Some(self.limited_open(row, async { self.wake().wake(session, place, config).await }).await)
    }

    /// Opens a session again: a CLI session in a new terminal, and a session of the Claude app with a wake.
    async fn resume_row(&self, row: &Row, context: &Context, threads: &[Row]) -> ResumeReply {
        let (sources, machine) = (&context.sources, &context.machine);
        let provider = row.text(key::PROVIDER);
        if provider == CLAUDE && row.text(key::SURFACE) == "app" {
            let woken = self.wake_desktop(row, sources, machine, false).await;
            return woken.unwrap_or_else(|| refused(CANNOT_OPEN));
        }
        let source = enabled_source(sources, row).filter(|source| is_resumable(row) && is_source_of(source, row));
        let Some(source) = source else { return refused(CANNOT_OPEN) };
        let (is_claude, id) = (provider == CLAUDE, row.text(key::EXTERNAL_ID));
        let inboxes = self.inboxes(sources, &machine.machine_id, &[row]).await;
        let state = row.text(key::STATE);
        let is_live = inboxes.status(row).is_live
            || state == "working"
            || (provider == "mcode" && state == "waiting")
            || row.fields.get(key::CAN_FOCUS).is_some_and(js::truthy)
            || row.hidden.pi_live
            || (is_claude && inboxes.cli.contains(id))
            || (provider == "mcode" && self.is_mcode_open(id).await);
        if is_live {
            return ResumeReply::Live;
        }
        let has_session = |app: &Row| {
            let mut ids = app.hidden.cli_session_ids.iter().flatten();
            !app.flag(key::REMOTE)
                && app.text(key::SURFACE) == "app"
                && ids.any(|other| other.to_lowercase() == id.to_lowercase())
        };
        if is_claude && threads.iter().any(has_session) {
            return refused(CANNOT_OPEN);
        }
        let data_dir = if is_claude { claude_home_of(source, &self.options().home) } else { source.data_dir() };
        let (tools, session) = (self.0.resume.clone(), row.clone());
        let open = move || {
            let row = ResumeRow {
                provider: session.text(key::PROVIDER),
                external_id: session.text(key::EXTERNAL_ID),
                cwd: session.text(key::CWD),
                title: session.text(key::TITLE),
                pi_session_file: session.hidden.pi_session_file.as_deref(),
            };
            resume_session(&row, &data_dir, &tools)
        };
        self.limited_open(row, async { scan_work(open).await? }).await
    }

    async fn is_mcode_open(&self, id: &str) -> bool {
        if !matches!(self.0.resume.platform, Platform::Linux | Platform::Windows) {
            return false;
        }
        let (mcode, id) = (self.0.mcode.clone(), id.to_owned());
        scan_work(move || McodeOpenCheck::new(&mcode).is_open(&id)).await.unwrap_or_default()
    }

    /// The open of the board, a phone, and the top bar.
    pub(super) async fn open_row(self, place: BoardRow, request: OpenRequest) -> Result<Opened, OpenError> {
        let fault = |error: &dyn std::fmt::Display| OpenError(error.to_string());
        let fail = |message: &str| Err(OpenError(message.to_owned()));
        let row = place.row().clone();
        if request.via.as_deref() == Some("resume") {
            let board = self.server().dashboard(false).await.map_err(|error| fault(&error))?;
            let RequestBoard { context, threads, .. } =
                self.request_board(&board).await.map_err(|error| fault(&error))?;
            let method = if row.text(key::SURFACE) == "app" { "wake" } else { "cli-resume" };
            return match self.resume_row(&row, &context, &threads).await {
                ResumeReply::Opened => Ok(Opened { method: method.to_owned(), raise: None }),
                ResumeReply::Live => fail("This session is live in another window."),
                ResumeReply::Refused { message, .. } => fail(&message),
            };
        }
        let sources = self.sources().await.map_err(|error| fault(&error))?;
        let Some(source) = enabled_source(&sources, &row) else {
            return fail("This session source is no longer enabled.");
        };
        let launcher = source.launcher();
        if !source.is_builtin() && launcher.is_empty() {
            return fail("This app profile needs its own installed app launcher.");
        }
        if !is_source_of(source, &row) {
            return fail("This session source changed. Refresh ASB before opening it.");
        }
        let opened = self.0.opener.open(&row, OpenRequest { launcher, ..request }).await?;
        // With Persistent unread off, an open reads the row: the group gets this read as a mark.
        if !self.tracker().has_persistent_unread() {
            let marked = self.set_mark(&place, Mark::Read, self.now()).await;
            marked.map_err(|error| fault(&error.message))?;
            self.record(&place, Some(SyncMark::Read { is_unread: false }), false).await;
        }
        Ok(opened)
    }

    /// The session of a reference, and the name that a native SendMessage of the caller takes for it.
    pub(super) async fn resolve(
        &self,
        request: &ResolveRequest,
        rows: &RequestBoard,
    ) -> Result<(Resolved, Option<Units>), Refusal> {
        let context = rows.context.with(&rows.threads);
        let resolved = resolve_session_reference(&request.reference, request.source_id.as_deref(), &context)?;
        let name = match &request.config_dir {
            Some(config_dir) => self.send_name(config_dir, &resolved, rows).await,
            None => None,
        };
        Ok((resolved, name))
    }

    async fn send_name(&self, config_dir: &str, resolved: &Resolved, rows: &RequestBoard) -> Option<Units> {
        let is_member = match (resolved.location, resolved.availability) {
            (Some("local"), "found") => false,
            (Some("member"), "found") => true,
            _ => return None,
        };
        let row = row_of(&rows.threads, &resolved.identity.as_ref()?.reference)?;
        let keys: Vec<String> = {
            let hidden = &rows.board.borrow().hidden;
            let keys = if is_member { hidden.member_message_keys.as_ref()? } else { &hidden.message_keys.keys_by_row };
            keys.get(row.text(key::ID))?.to_vec()
        };
        let registry = BoundIo(self).registry(config_dir).await?;
        let mut records = registry.records.iter().filter(|record| {
            (record.entrypoint.as_deref() == Some("asb-relay")) == is_member && keys.contains(&record.session_id)
        });
        let (record, None) = (records.next()?, records.next()) else { return None };
        let name = &record.name;
        let is_only = registry.records.iter().filter(|record| record.name == *name).count() == 1;
        let is_good = !name.is_empty() && !is_phone_name(&name.trim().to_string_lossy()) && is_only;
        is_good.then(|| name.clone())
    }

    /// `asb agent open-session`
    pub(super) async fn open_session_reply(&self, request: &ResolveRequest, rows: &RequestBoard) -> Lossless {
        let resolved = self.resolve(request, rows).await;
        let identity = resolved.as_ref().ok().and_then(|(resolved, _)| resolved.identity.as_ref());
        let compact = identity.and_then(|identity| parse_reference(&identity.reference).ok());
        let start = [
            ("apiVersion", Lossless::Number(1.0)),
            ("ok", Lossless::Bool(true)),
            ("command", text("open-session")),
            ("compactReference", compact.map_or(Lossless::Null, |reference| text(&reference.compact()))),
        ];
        let fields = match resolved {
            Err(refused) => refusal(refused.message, Some(refused.code)),
            Ok((resolved, name)) if resolved.location == Some("member") => {
                self.open_member(&resolved, name, rows).await
            }
            Ok((resolved, name)) => self.open_local(&resolved, name, rows).await,
        };
        object(start.into_iter().chain(fields))
    }

    /// A session of a member that its member can send to now (a live one, or a closed one that it can wake) gets one proxy row here. Nothing starts there
    /// before a message. An older member never answers ready.
    async fn open_member(
        &self,
        resolved: &Resolved,
        name: Option<Units>,
        rows: &RequestBoard,
    ) -> Vec<(&'static str, Lossless)> {
        let machine_name = resolved.display.as_ref().and_then(|display| display.machine_name.clone());
        let machine_name = machine_name.unwrap_or_default();
        let session = resolved.identity.clone().filter(|_| resolved.availability == "found").and_then(|identity| {
            let row = row_of(&rows.threads, &identity.reference).filter(|row| row.flag(key::REMOTE))?;
            let hidden = &rows.board.borrow().hidden;
            let session_ids = hidden.member_message_keys.as_ref().and_then(|keys| keys.get(row.text(key::ID)));
            let (session_ids, name) = (session_ids.unwrap_or_default().to_vec(), row.text(key::TITLE).into());
            Some(OnDemandSession { identity, session_ids, name })
        });
        let has_row = match (session, &self.options().relay) {
            (Some(session), Some(relay)) => relay.open_on_demand(session).await,
            _ => false,
        };
        // A proxy row that already has a Send name stays live.
        if !has_row && name.is_none() {
            return refusal(&format!("Open it on {machine_name}."), None);
        }
        let note = format!(
            "If the session is closed on {machine_name}, ASB there starts it with no window for one turn when it gets a message."
        );
        let mut fields = vec![("location", text("member")), notes([note])];
        match name {
            Some(name) => fields.extend([("result", text("live")), ("sendName", Lossless::String(name))]),
            None => fields.push(("result", text("opened"))),
        }
        fields
    }

    async fn open_local(
        &self,
        resolved: &Resolved,
        name: Option<Units>,
        rows: &RequestBoard,
    ) -> Vec<(&'static str, Lossless)> {
        let refused_for = |code| refusal(not_sent_message(code).unwrap_or(CANNOT_OPEN), Some(code));
        if resolved.availability != "found" {
            return refused_for(resolved.availability);
        }
        let identity = resolved.identity.as_ref().filter(|_| resolved.location == Some("local"));
        let Some(identity) = identity else { return refusal(CANNOT_OPEN, None) };
        let Some(row) = row_of(&rows.threads, &identity.reference) else { return refused_for("ambiguous-identity") };
        let RequestBoard { context, threads, .. } = rows;
        // The fields of a reply, with the name for a live session.
        let with_name = |reply: ResumeReply| {
            let name = name.clone().filter(|_| reply == ResumeReply::Live);
            let mut fields = reply_fields(reply);
            fields.extend(name.map(|name| ("sendName", Lossless::String(name))));
            fields
        };
        if is_resumable(row) {
            return with_name(self.resume_row(row, context, threads).await);
        }
        let (provider, is_app) = (row.text(key::PROVIDER), row.text(key::SURFACE) == "app");
        let is_claude_app = provider == CLAUDE && is_app;
        let inboxes = self.inboxes(&context.sources, &context.machine.machine_id, &[row]).await;
        let status = inboxes.status(row);
        if !status.is_supported || provider == "antigravity" {
            return refusal(CANNOT_OPEN, None);
        }
        if status.is_live {
            if is_claude_app {
                self.hold_woken(row);
            }
            return with_name(ResumeReply::Live);
        }
        if is_claude_app && let Some(woken) = self.wake_desktop(row, &context.sources, &context.machine, false).await {
            let is_opened = woken == ResumeReply::Opened;
            let mut fields = with_name(woken);
            if is_opened {
                fields.push(notes([WAKE_NOTE.to_owned()]));
            }
            return fields;
        }
        let place = BoardRow::find(&rows.board, row.text(key::ID));
        let open = async {
            let Some(place) = place.filter(|_| provider == "opencode" || is_app) else {
                return Ok(refused(CANNOT_OPEN));
            };
            let opened = self.clone().open_row(place, OpenRequest::default()).await;
            opened.map(|_| ResumeReply::Opened).map_err(|error| io::Error::other(error.to_string()))
        };
        let reply = self.limited_open(row, open).await;
        let is_opened = reply == ResumeReply::Opened;
        let mut fields = reply_fields(reply);
        if is_opened && provider == CLAUDE {
            let is_full = inboxes.desktop.len() >= MAX_LIVE_SESSIONS;
            let full =
                is_full.then(|| "Claude Desktop has 10 live sessions. This open can close an idle one.".to_owned());
            let start = "Claude Desktop starts it when you select it.".to_owned();
            fields.push(notes([start].into_iter().chain(full)));
        }
        fields
    }
}

/// The one row with this reference.
fn row_of<'a>(threads: &'a [Row], reference: &str) -> Option<&'a Row> {
    let mut rows = threads.iter().filter(|row| row.text(key::REFERENCE) == reference);
    let row = rows.next()?;
    rows.next().is_none().then_some(row)
}
