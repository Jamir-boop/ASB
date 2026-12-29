//! The binder of this engine: the reads behind `targets`, and the wake of a closed Claude Desktop session on a send (`boundIo`, `bindOrWake`, and
//! `defaultBinder` of `src/switchboard.mjs`).

use std::fs;
use std::io;
use std::rc::Rc;

use crate::tasks::scan_work;
use asb_core::claude::registry::RegistryIo;
use asb_core::path;
use asb_core::platform::Platform;
use asb_core::references::ReferenceType;
use asb_core::resume::ResumeReply;
use asb_core::row::{Row, key};
use asb_core::runtime_text::uninterrupted;
use asb_core::safe_file::{mode, owned};
use asb_core::sources::AppSource;
use asb_core::sqlite::{self, query_sqlite_json};
use std::time::Duration;
use tokio::time::{Instant, sleep};

use crate::relay::homes::real_path;
use crate::relay::{BindRequest, TargetBinder, Wake};
use crate::server::{BindRefusal, BindRow, RowBind};
use crate::status::CLAUDE;
use crate::targets::{
    Binding, Bound, ReferenceContext, Refusal, Registry, Send, TargetIo, bind_member_target, not_sent_message,
};
use crate::usage::LocalFuture;
use crate::wiring::{Switchboard, claude_config_home, claude_home_of, open_code_bridge_home};

/// The time between two binds of a session that starts.
const WAKE_POLL: Duration = Duration::from_millis(250);

/// One bind.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Wish<'a> {
    pub reference: &'a str,
    pub message_id: &'a str,
    /// 0 for a check, which never starts a process.
    pub remaining_ms: f64,
    /// A closed session that ASB can wake is good for a check.
    pub wake_ready: bool,
    /// The time for the wake before the write of the relay.
    pub wake_within: Option<Duration>,
}

impl<'a> Wish<'a> {
    pub fn check(reference: &'a str, message_id: &'a str) -> Self {
        Self { reference, message_id, remaining_ms: 0.0, wake_ready: false, wake_within: None }
    }

    fn send(&self) -> Send<'a> {
        Send { message_id: Some(self.message_id), remaining_ms: self.remaining_ms }
    }
}

/// What can take the message.
#[derive(Clone, Debug)]
pub(crate) enum Reach {
    Bound(Bound),
    /// Nothing runs now, and a send wakes the session.
    WakeReady,
}

/// Why a message cannot go out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotBound {
    pub code: &'static str,
    pub message: String,
}

impl NotBound {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    fn wake_refused(message: impl Into<String>) -> Self {
        Self::new("wake-refused", message)
    }
}

impl From<Refusal> for NotBound {
    fn from(refusal: Refusal) -> Self {
        Self::new(refusal.code, refusal.message)
    }
}

/// The reads of the binder.
pub(crate) struct BoundIo<'a>(pub &'a Switchboard);

impl TargetIo for BoundIo<'_> {
    fn platform(&self) -> Platform {
        self.0.options().platform
    }

    fn now_ms(&self) -> f64 {
        self.0.now() as f64
    }

    fn pid(&self) -> u32 {
        std::process::id()
    }

    /// Windows has no mode bits: there ASB Bridge proves the user of the target at the write.
    async fn registry(&self, config_dir: &str) -> Option<Registry> {
        let (registry, platform) = (self.0.options().claude_registry.clone(), self.platform());
        let folder = path::join(&[config_dir, "sessions"]);
        let read = move || {
            let root = real_path(&folder).ok()?;
            let info = uninterrupted(|| fs::metadata(&root)).ok()?;
            let is_private = platform.is_windows() || (owned(&info, platform) && mode(&info) & 0o077 == 0);
            if !info.is_dir() || !is_private {
                return None;
            }
            let records = registry.read_live(&[&root], platform.is_windows(), &RegistryIo::system()).ok()?;
            Some(Registry { root, records: records.into() })
        };
        scan_work(read).await.ok().flatten()
    }

    /// The same folder that the readers of a Claude source read.
    async fn claude_root(&self, source: &AppSource) -> Option<String> {
        let folder = path::join(&[&claude_home_of(source, &self.0.options().home), "sessions"]);
        scan_work(move || real_path(&folder).ok()).await.ok().flatten()
    }

    async fn receiver_claim(&self, source: &AppSource, app_id: &str) -> Option<sqlite::Row> {
        const CLAIM: &str = "select pid, proc_start from receiver where singleton = 1;";
        let file = path::join(&[&source.data_dir(), "plugin-state", "asb-bridge", &format!("{app_id}.sqlite")]);
        let rows = scan_work(move || query_sqlite_json(file, CLAIM)).await.ok()?.ok()?;
        rows.into_iter().next()
    }

    /// A Claude session has only the home of its source, and a Codex task the homes that the relay serves.
    async fn target_homes(&self, kind: ReferenceType, source: &AppSource) -> Vec<String> {
        let options = self.0.options();
        match kind {
            ReferenceType::ClaudeCli | ReferenceType::ClaudeLocal => vec![claude_home_of(source, &options.home)],
            ReferenceType::OpenCode => {
                let (env, home) = (options.env.clone(), options.home.clone());
                let found = scan_work(move || open_code_bridge_home(&env, &home)).await;
                vec![found.unwrap_or_else(|_| claude_config_home(&options.env, &options.home))]
            }
            ReferenceType::Codex | ReferenceType::Agy | ReferenceType::Pi | ReferenceType::Mcode => {
                let Some(relay) = &options.relay else { return Vec::new() };
                let sources = self.0.sources().await.unwrap_or_default();
                relay.home_paths(sources).await.unwrap_or_default()
            }
            ReferenceType::ClaudeRemote => Vec::new(),
        }
    }

    fn owned_wake(&self, cli_session_id: &str) -> Option<u32> {
        self.0.wake().owned_process(cli_session_id)
    }

    fn hold_wake(&self, cli_session_id: &str) {
        self.0.wake().hold(cli_session_id);
    }
}

fn is_closed(result: &Result<Bound, Refusal>) -> bool {
    matches!(result, Err(refusal) if refusal.code == "not-live")
}

fn reach(result: Result<Bound, Refusal>) -> Result<Reach, NotBound> {
    Ok(Reach::Bound(result?))
}

impl Switchboard {
    /// `bind`, and when it finds no live receiver for a closed row of the Claude app that ASB can wake: a wake (with the limits of an open), a wait for
    /// the hidden process, and one more bind. A wake that is busy or stopping is a wait inside the budget.
    pub(crate) async fn bind_or_wake(
        &self,
        wish: &Wish<'_>,
        context: &ReferenceContext<'_>,
        bind: impl AsyncFn() -> Result<Bound, Refusal>,
    ) -> Result<Reach, NotBound> {
        let first = bind().await;
        if !is_closed(&first) {
            return reach(first);
        }
        let is_target = |row: &&Row| !row.flag(key::REMOTE) && row.text(key::REFERENCE) == wish.reference;
        let is_app = |row: &&Row| row.text(key::PROVIDER) == CLAUDE && row.text(key::SURFACE) == "app";
        let Some(row) = context.threads.iter().find(is_target).filter(is_app) else { return reach(first) };
        // The same rule as `canMessage` of the row: `canWake` from the scan, and the wake config now.
        let can_wake = async || {
            row.flag(key::CAN_WAKE) && {
                let config = self.wake().config().await.ok().flatten();
                self.wake_source(row, context.sources, config.as_ref()).is_some()
            }
        };
        // A check with no time to send never starts a process.
        if wish.remaining_ms <= 0.0 || wish.remaining_ms.is_nan() {
            return if wish.wake_ready && can_wake().await { Ok(Reach::WakeReady) } else { reach(first) };
        }
        let out_of_time = || match wish.wake_within {
            // Every sender knows this reason.
            Some(_) => NotBound::new("binding-expired", not_sent_message("binding-expired").unwrap_or_default()),
            None => NotBound::wake_refused("ASB could not start this session in time. Try again in a moment."),
        };
        let wake_wait = self.options().wake_wait;
        let budget = wish.wake_within.map_or(wake_wait, |within| within.min(wake_wait));
        if budget <= WAKE_POLL {
            return if can_wake().await { Err(out_of_time()) } else { reach(first) };
        }
        let session_ids = row.hidden.cli_session_ids.as_deref().unwrap_or_default();
        let is_owned = || session_ids.iter().any(|id| self.wake().owned_process(id).is_some());
        let end = Instant::now() + budget;
        let mut has_started = false;
        loop {
            // One start for each send: a process that ends before it takes the message is not started again.
            if has_started && !is_owned() {
                return Err(NotBound::wake_refused(
                    "The session stopped before it took the message. Try again in a moment.",
                ));
            }
            let Some(woken) = self.wake_desktop(row, context.sources, context.machine, true).await else {
                return reach(first);
            };
            match woken {
                ResumeReply::Refused { code: Some("busy"), .. } => {}
                ResumeReply::Refused { message, .. } => return Err(NotBound::wake_refused(message)),
                ResumeReply::Opened | ResumeReply::Live => {
                    has_started |= woken == ResumeReply::Opened;
                    let bound = bind().await;
                    // `Live` with no process of ASB: another process has the session, and no wake can make it take the message.
                    if !is_closed(&bound) || (woken == ResumeReply::Live && !is_owned()) {
                        return reach(bound);
                    }
                }
            }
            if Instant::now() + WAKE_POLL >= end {
                return Err(out_of_time());
            }
            sleep(WAKE_POLL).await;
        }
    }

    /// The bind of one next-step answer and of the messages of the board, the phones, and the members: only the homes of the target source.
    pub(crate) async fn bind_member(&self, wish: &Wish<'_>, context: &ReferenceContext<'_>) -> Result<Reach, NotBound> {
        let io = BoundIo(self);
        self.bind_or_wake(wish, context, async || bind_member_target(wish.reference, wish.send(), context, &io).await)
            .await
    }

    /// The same with the cached rows. The error is a fault.
    async fn bind_cached(&self, wish: &Wish<'_>) -> io::Result<Result<Reach, NotBound>> {
        let board = self.server().dashboard(false).await.map_err(|error| io::Error::other(error.to_string()))?;
        let threads = board.borrow().threads.clone();
        let context = self.context().await?;
        Ok(self.bind_member(wish, &context.with(&threads)).await)
    }

    /// The bind of a phone message and of a next-step answer.
    pub(crate) fn row_binder(&self) -> BindRow {
        let board = self.clone();
        Rc::new(move |RowBind { reference, message_id, remaining_ms }| {
            let board = board.clone();
            Box::pin(async move {
                let remaining_ms = remaining_ms as f64;
                let wish = Wish { remaining_ms, ..Wish::check(&reference, &message_id) };
                match board.bind_cached(&wish).await {
                    Ok(Ok(Reach::Bound(bound))) => Ok(bound.binding),
                    Ok(Err(NotBound { code, message })) => {
                        Err(BindRefusal { code, message: (code == "wake-refused").then_some(message) })
                    }
                    Ok(Ok(Reach::WakeReady)) | Err(_) => Err(BindRefusal::default()),
                }
            })
        })
    }
}

/// The receiving side of an exact member send, with the wake on send of a closed Desktop session.
impl TargetBinder for Switchboard {
    fn bind(&self, request: BindRequest) -> LocalFuture<Result<Binding, &'static str>> {
        let board = self.clone();
        Box::pin(async move {
            let BindRequest { reference, message_id, remaining_ms, wake } = request;
            let wish = Wish {
                remaining_ms: remaining_ms as f64,
                wake_ready: wake == Wake::IfPossible,
                wake_within: match wake {
                    Wake::IfPossible => None,
                    Wake::WithinMs(ms) => Some(Duration::from_millis(ms.max(0).unsigned_abs())),
                },
                ..Wish::check(&reference, &message_id)
            };
            match board.bind_cached(&wish).await {
                Ok(Ok(Reach::Bound(bound))) => Ok(bound.binding),
                // The relay only checks here that a send has a target.
                Ok(Ok(Reach::WakeReady)) => Ok(Binding::default()),
                Ok(Err(NotBound { code, .. })) => Err(code),
                Err(_) => Err(""),
            }
        })
    }
}
