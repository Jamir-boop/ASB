//! The HTTP server of the engine on `127.0.0.1` (`src/asb-server.mjs`): the board, the phone gateway, ASB Bridge, the relay, and the top bar use it.
//!
//! A route exists only when the engine gives its function. Each request runs in its own task to its end, also when its client goes away. No borrow of the
//! state lives over an `await`.

mod activity;
mod agent;
mod answer;
mod chat;
mod files;
mod list;
mod message;
mod palette;
mod panel;
mod routes;
mod rows;
mod services;
mod settings;
mod ui;

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use asb_core::claude::desktop::ClaudeReader;
use asb_core::js::{self, Lossless};
use asb_core::machine_group::{object, text};
use asb_core::opener::OpenError;
use asb_core::platform::{Env, Platform};
use asb_core::program::log_error;
use asb_core::reader::LoadError;
use asb_core::requests::MAX_WAIT_MS;
use asb_core::row::Row;
use asb_core::runtime_text::{address_text, listen_message};
use asb_core::sources::AppSource;
use tokio::task::{JoinSet, spawn_blocking};

use crate::HttpError;
use crate::gateway::PeerReply;
use crate::group::{MemberChat, MemberMessage, PeerDevice, Reply};
use crate::http::{Server, ServerSettings};
use crate::open::Opened;
use crate::questions::{RequestStore, Subscription};
use crate::saved_list::ReadRevision;
use crate::snapshot::{Invalidation, Opens, SharedBoard, Snapshot, SnapshotOptions};
use crate::tasks::{run_from_now, run_to_end};
use crate::usage::{Clock, LocalFuture};
use crate::watchers::{FileWatch, Watch};

use agent::QuestionTimer;
use answer::Answers;
use list::Lists;
use message::Messages;
use palette::PaletteStore;
use ui::Windows;

pub use panel::panel_summary;
pub use services::*;

/// What the engine gives the server. `new` has no service, so only the board routes exist.
pub struct ServerOptions {
    /// The token of the ASB window and of `asb`; empty for none. Never in a log, an error, or a reply.
    pub source_token: String,
    pub app_version: String,
    pub root_dir: String,
    pub sources_path: String,
    /// `palette.json`; empty for a palette in memory only.
    pub palette_path: String,
    pub max_usage_import_bytes: usize,
    pub env: Env,
    pub platform: Platform,
    pub home: String,
    pub log: Box<dyn Fn(&str)>,
    /// Stops the engine after the reply of `/api/engine/stop`.
    pub on_stop: Option<Rc<dyn Fn()>>,
    pub panel_machines: Option<PanelMachines>,
    pub rows: Option<Rc<dyn RowActions>>,
    pub open_row: OpenRow,
    pub sources: Option<Rc<dyn SourceActions>>,
    pub read_sources: Rc<dyn Fn() -> LocalFuture<io::Result<Vec<AppSource>>>>,
    pub phone: Option<Rc<dyn PhoneActions>>,
    pub claude_hook_status: Option<HookStatus>,
    pub codex_hook_status: Option<HookStatus>,
    pub group: Option<Rc<dyn GroupActions>>,
    pub relay: Option<Rc<dyn RelayActions>>,
    pub bridge: Option<Rc<dyn BridgeActions>>,
    pub messages: Option<Rc<dyn MessageActions>>,
    pub usage: Option<Rc<dyn UsageActions>>,
    pub usage_backup: Option<Rc<dyn BackupActions>>,
    pub agent: Option<Rc<dyn AgentActions>>,
    /// The open questions and approvals for the phone.
    pub requests: Option<RequestStore>,
    /// The switches: questions, approvals, messages, and message text.
    pub answer_ready: Rc<dyn Fn() -> bool>,
    pub approve_ready: Rc<dyn Fn() -> bool>,
    pub message_ready: Rc<dyn Fn() -> bool>,
    pub send_text_ready: Rc<dyn Fn() -> bool>,
    pub phone_paired: Rc<dyn Fn() -> Outcome<bool>>,
    /// A phone was here in the last milliseconds.
    pub phone_seen_within: Rc<dyn Fn(i64) -> Outcome<bool>>,
    pub watch_agy: Option<WatchAgy>,
    /// `None`: no row can take a phone message.
    pub bind_row: Option<BindRow>,
    /// `None`: no answer goes into agy or mcode.
    pub type_answer: Option<TypeAnswer>,
    /// The machine ID of the scans; empty for none.
    pub machine_id: Rc<dyn Fn() -> String>,
    /// The reader of the scans, for the transcripts of the chat route.
    pub claude_reader: Arc<ClaudeReader>,
    /// The longest held wait for an answer.
    pub question_wait_ms: i64,
    pub question_tick: Duration,
    /// The time between two forced scans while a question is open.
    pub question_reload_ms: i64,
}

impl ServerOptions {
    pub fn new(env: &Env, platform: Platform, home: &str) -> Self {
        Self {
            source_token: String::new(),
            app_version: String::new(),
            root_dir: String::new(),
            sources_path: String::new(),
            palette_path: String::new(),
            max_usage_import_bytes: 64 * 1024 * 1024,
            env: env.clone(),
            platform,
            home: home.to_owned(),
            log: Box::new(log_error),
            on_stop: None,
            panel_machines: None,
            rows: None,
            open_row: Rc::new(|_, _| {
                Box::pin(async { Err(OpenError("This session cannot open from ASB.".to_owned())) })
            }),
            sources: None,
            read_sources: Rc::new(|| Box::pin(async { Ok(Vec::new()) })),
            phone: None,
            claude_hook_status: None,
            codex_hook_status: None,
            group: None,
            relay: None,
            bridge: None,
            messages: None,
            usage: None,
            usage_backup: None,
            agent: None,
            requests: None,
            answer_ready: Rc::new(|| false),
            approve_ready: Rc::new(|| false),
            message_ready: Rc::new(|| false),
            send_text_ready: Rc::new(|| false),
            phone_paired: Rc::new(|| Box::pin(async { Ok(false) })),
            phone_seen_within: Rc::new(|_| Box::pin(async { Ok(false) })),
            watch_agy: None,
            bind_row: None,
            type_answer: None,
            machine_id: Rc::new(String::new),
            claude_reader: Arc::default(),
            question_wait_ms: MAX_WAIT_MS,
            question_tick: Duration::from_secs(5),
            question_reload_ms: 30_000,
        }
    }
}

/// `setInterval`: it ends when the value goes away.
fn every(period: Duration, run: impl Fn() + 'static) -> JoinSet<()> {
    let mut task = JoinSet::new();
    task.spawn_local(async move {
        loop {
            tokio::time::sleep(period).await;
            run();
        }
    });
    task
}

/// Runs file work on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, HttpError> {
    spawn_blocking(work).await.map_err(|error| HttpError::new(500, error.to_string()))
}

/// `{ "error": message }` for a caller of this machine or of another one.
fn refusal(status: u16, message: &str) -> PeerReply {
    PeerReply { status, body: object([("error", text(message))]) }
}

struct Inner {
    options: ServerOptions,
    now: Clock,
    watch: Rc<dyn FileWatch>,
    is_service: bool,
    sources_revision: ReadRevision,
    snapshot: Snapshot,
    server: OnceCell<Rc<Server>>,
    palette: PaletteStore,
    lists: RefCell<Lists>,
    windows: Windows,
    opens: Opens<Result<Opened, OpenError>>,
    questions: RefCell<Option<QuestionTimer>>,
    /// The watch of an agy approval, by request ID.
    // shortcut: a watch whose request ends without a phone answer stays until the server closes, as in 1.26.0; end it with its request when it costs
    agy_watches: RefCell<HashMap<String, Watch>>,
    codex_changes: RefCell<Option<Subscription>>,
    answers: RefCell<Answers>,
    messages: RefCell<Messages>,
    note_sweep: RefCell<Option<JoinSet<()>>>,
}

impl Inner {
    fn now(&self) -> i64 {
        (self.now)()
    }

    /// 0 before `listen`: no request comes then.
    fn port(&self) -> u16 {
        self.server.get().map_or(0, |server| server.address().port())
    }

    /// The end of the last connection.
    fn stop(&self) {
        self.windows.stop();
        self.questions.take();
        self.codex_changes.take();
        self.note_sweep.take();
        // The end of a watch can use the server.
        drop(self.agy_watches.take());
    }
}

/// The server. A copy is the same server. It needs a `LocalSet`.
#[derive(Clone)]
pub struct AsbServer(Rc<Inner>);

impl AsbServer {
    /// The clock, the file watches, and the service mode are the ones of `snapshot`, and the server sets its `event_fields`.
    pub fn new(mut snapshot: SnapshotOptions, options: ServerOptions) -> Self {
        let palette = PaletteStore::read(&options.palette_path, &options.log);
        Self(Rc::new_cyclic(|inner: &Weak<Inner>| {
            if options.panel_machines.is_some() {
                let inner = inner.clone();
                snapshot.event_fields = Some(Rc::new(move |board| {
                    let inner = inner.upgrade();
                    Box::pin(async move { inner?.panel_fields(board?).await })
                }));
            }
            Inner {
                now: snapshot.now.clone(),
                watch: snapshot.watch.clone(),
                is_service: snapshot.is_service,
                sources_revision: snapshot.sources_revision.clone(),
                snapshot: Snapshot::new(snapshot),
                server: OnceCell::new(),
                palette,
                lists: RefCell::default(),
                windows: Windows::default(),
                opens: Opens::default(),
                questions: RefCell::default(),
                agy_watches: RefCell::default(),
                codex_changes: RefCell::default(),
                answers: RefCell::default(),
                messages: RefCell::default(),
                note_sweep: RefCell::default(),
                options,
            }
        }))
    }

    /// Listens on `127.0.0.1`, the only address of this server, and starts the scans and the watches. Port 0 takes a free one.
    pub async fn listen(&self, port: u16) -> io::Result<SocketAddr> {
        js::keep_time_zone();
        let inner = self.0.clone();
        let handler = move |request, response| inner.clone().serve(request, response);
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let server = Server::listen(address, ServerSettings::LOOPBACK, None, handler).await;
        // The command shows this text.
        let server =
            server.map_err(|error| io::Error::new(error.kind(), listen_message(&error, &address_text(address))))?;
        let address = server.address();
        // No request runs before this: it needs the next turn of the `LocalSet`.
        let _ = self.0.server.set(Rc::new(server));
        let inner = Rc::downgrade(&self.0);
        let changes = self.0.options.requests.as_ref().map(|requests| {
            requests.on_change(move || {
                if let Some(inner) = inner.upgrade() {
                    inner.snapshot.invalidate("asb-agent-wait", Invalidation::SOFT);
                }
            })
        });
        self.0.codex_changes.replace(changes);
        let inner = Rc::downgrade(&self.0);
        let sweep = move || {
            if let Some(inner) = inner.upgrade() {
                inner.prune_notes();
            }
        };
        self.0.note_sweep.replace(Some(every(Duration::from_secs(60), sweep)));
        self.0.snapshot.start();
        Ok(address)
    }

    /// Stops the scans, the watches, the event streams, and the listener now. The result waits for the requests that run; `close_all_connections` ends
    /// them.
    pub fn close(&self) -> LocalFuture<()> {
        self.0.snapshot.close();
        let inner = self.0.clone();
        // A connection that the listener takes after the call would miss `close_all_connections`, and the result would wait for it.
        run_from_now(async move {
            if let Some(server) = inner.server.get().cloned() {
                server.close().await;
            }
            inner.stop();
        })
    }

    pub fn close_all_connections(&self) {
        if let Some(server) = self.0.server.get() {
            server.close_all_connections();
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.0.snapshot
    }

    /// `dashboardForRequest`: the board, after a scan with `is_forced`.
    pub fn dashboard(&self, is_forced: bool) -> impl Future<Output = Result<SharedBoard, LoadError>> + use<> {
        self.0.snapshot.load(is_forced)
    }

    /// The reason `phone-text` (a change of the phone text switch) also drops the saved lists with question text.
    pub fn invalidate_dashboard(&self, reason: &str, change: Invalidation) {
        if reason == "phone-text" {
            self.0.lists.borrow_mut().drop_texts();
        }
        self.0.snapshot.invalidate(reason, change);
    }

    /// A board window reported in the last 45 s, or its event stream is open.
    pub fn is_board_open(&self) -> bool {
        self.0.last_window().is_some()
    }

    /// The newest board plays the sound of the engine: the same window as for `show-window`. `false`: no board, or no file.
    pub fn play_board_sound(&self, file: &str) -> bool {
        self.0.play_board_sound(file)
    }

    /// The open requests of a row in the form of the phone: the approval first, then the question. A member row has its own ones.
    pub fn open_requests(&self, row: &Row) -> Vec<Lossless> {
        self.0.open_requests(row)
    }

    /// The approve switch is on, and a phone was here in the last minute.
    pub async fn phone_approval_recently_seen(&self) -> Result<bool, HttpError> {
        self.0.phone_approval_recently_seen().await
    }

    /// The answer of a phone of another machine for a row of this one, which applies its own switches. `None`: the engine takes no answers.
    pub fn answer_local_thread(&self, thread_id: &str, answer: Lossless, device: Option<PeerDevice>) -> Option<Reply> {
        self.0.options.requests.as_ref()?;
        let (server, id) = (self.0.clone(), thread_id.to_owned());
        Some(run_to_end(async move { server.answer_for_member(&id, &answer, device).await }))
    }

    /// The chat of a row of this machine for another one, which checked the rights.
    pub fn chat_member(&self, chat: MemberChat) -> Reply {
        let server = self.0.clone();
        run_to_end(async move { server.chat_member(chat).await })
    }

    /// The message of another machine to a row of this one, which checked the rights.
    pub fn message_member(&self, message: MemberMessage) -> Reply {
        let server = self.0.clone();
        run_to_end(async move { server.message_member(message).await })
    }

    pub fn has_open_phone_requests(&self) -> bool {
        self.0.options.requests.as_ref().is_some_and(|requests| !requests.open_requests().is_empty())
    }
}
