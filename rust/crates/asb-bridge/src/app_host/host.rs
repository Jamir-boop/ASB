//! The host of one Pi or OpenCode session, and the stdio loop with the ASB extension inside that app.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Waker};
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::limits::CONNECTOR_LINE;
use asb_core::opencode::rows::open_code_bridge_id;
use asb_core::path::{basename, current_dir, dirname, join};
use asb_core::platform::{Env, Platform, current_env, home_dir};
use asb_core::platform_paths::pi_bridge_state_dir;
use asb_core::program::{Stream, log_error, write_or_else};
use asb_core::requests::MAX_DISPLAY_TEXT;
use indexmap::{IndexMap, IndexSet};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::sync::{Notify, oneshot};
use tokio::task::{AbortHandle, JoinHandle, spawn_local};
use tokio::time::sleep;

use crate::abort::{AbortController, AbortSignal};
use crate::approval::{Decision, RETRY_DELAY, shown, wait_for_decision, wait_for_question};
use crate::bridge::Bridge;
use crate::codex_hook::install_once_signals;
use crate::delivery::DeliveryRefused;
use crate::engine_client::{EngineRequest, engine_request, engine_runtime};
use crate::host::{Delivered, Delivery, DeliveryError, Host, Input, Inputs, LatestInput, LocalFuture, Runtime};
use crate::mcp::StdinReader;
use crate::peer::{NameBase, bridge_name_base, remove_stale_receivers};
use crate::platform::bridge_socket_directory;
use crate::plugin_config::read_plugin_config;
use crate::tools::{LIST_SESSIONS_INPUT, list_sessions, send_message, status_brief};
use crate::zod::{self, units_of};

use super::protocol::{
    LineReader, PiKind, PiState, ToExtension, ToHost, encode_to_extension, parse_to_host, unavailable,
};

pub const PI_RECEIVER_ERROR: &str = "This Pi session has no active ASB receiver. The ASB Pi extension starts it when the session starts. No tool restarts it.";
const OPENCODE_RECEIVER_ERROR: &str = "This OpenCode session has no active receiver or has more than one registration. \
    The receiver starts at the first turn and when OpenCode loads a session that registered before. \
    If it stays inactive during a turn, ask the user to open the ASB Bridge plugin. No tool restarts it.";
const LATE_KEPT: usize = 500;
const READ_CHUNK_BYTES: usize = 64 * 1024;
/// When a session ends or changes in this time, the waiting messages did not go out, so their senders get a
/// receipt. Without this pause, the messages would go to an app that no longer reads.
const START_PAUSE: Duration = Duration::from_millis(50);

/// The app whose session a helper process serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum App {
    Pi,
    Opencode,
}

impl App {
    const fn name(self) -> &'static str {
        match self {
            Self::Pi => "Pi",
            Self::Opencode => "OpenCode",
        }
    }

    /// The transport of the status, and the start of the row names.
    const fn transport(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Opencode => "opencode",
        }
    }

    const fn entrypoint(self) -> &'static str {
        match self {
            Self::Pi => "pi-asb-bridge",
            Self::Opencode => "opencode-asb-bridge",
        }
    }

    const fn receiver_error(self) -> &'static str {
        match self {
            Self::Pi => PI_RECEIVER_ERROR,
            Self::Opencode => OPENCODE_RECEIVER_ERROR,
        }
    }

    /// The keys of the session ID in the registry row and in the status.
    const fn session_keys(self) -> (&'static str, &'static str) {
        match self {
            Self::Pi => ("piSessionId", "piSessionId"),
            Self::Opencode => ("opencodeSessionId", "openCodeSessionId"),
        }
    }

    /// The time for the answer of the extension. Then the message is `unknown`. OpenCode answers after its own write.
    const fn answer_wait(self) -> Duration {
        match self {
            Self::Pi => Duration::from_secs(10),
            Self::Opencode => Duration::from_secs(60),
        }
    }

    /// The session ID in the Bridge.
    fn thread_id(self, session_id: &str) -> Option<String> {
        match self {
            Self::Pi => zod::uuid().fit(&Units::from(session_id).into()).map(|_| session_id.to_owned()),
            Self::Opencode => Some(open_code_bridge_id(session_id)),
        }
    }

    /// The state folder without an `asb-bridge.json`.
    fn state_dir(self, env: &Env, home: &str, platform: Platform) -> String {
        match self {
            Self::Pi => pi_bridge_state_dir(env, home, platform),
            Self::Opencode => join(&[home, ".local", "state", "asb-bridge"]),
        }
    }
}

/// Classifies a delivery for Pi (`piKind`): non-phone is `peer`, phone with `CONNECTOR_LINE` at the start or
/// in the last line is `connector`, and other phone input is `phone`.
pub fn pi_kind(text: &Units, phone: bool) -> PiKind {
    if !phone {
        return PiKind::Peer;
    }
    let marker = Units::from(CONNECTOR_LINE);
    let needle = marker.as_slice();
    let units = text.as_slice();
    if units.starts_with(needle) {
        return PiKind::Connector;
    }
    let last_line = match units.iter().rposition(|&u| u == b'\n' as u16) {
        Some(pos) => &units[pos + 1..],
        None => units,
    };
    if last_line.windows(needle.len()).any(|w| w == needle) { PiKind::Connector } else { PiKind::Phone }
}

type SendFn = Rc<dyn Fn(ToExtension)>;

struct Waiting {
    tx: oneshot::Sender<Result<Input, DeliveryError>>,
    timer: AbortHandle,
}

struct AppHostInner {
    app: App,
    session_id: String,
    title: RefCell<Option<String>>,
    mode: RefCell<String>,
    pid: u32,
    send: SendFn,
    wait: Duration,
    waiting: RefCell<HashMap<String, Waiting>>,
    consumed: RefCell<Vec<Input>>,
    /// The deliveries whose answer did not come in time.
    late: RefCell<IndexSet<String>>,
    state: Cell<PiState>,
    latest: RefCell<LatestInput>,
    next_run: RefCell<Option<Input>>,
    closed: Cell<bool>,
}

/// Controller handle returned by [`create_app_host`] alongside the [`Host`] implementation.
#[derive(Clone)]
pub struct AppHostHandle(Rc<AppHostInner>);

/// [`Host`] implementation for one session of Pi or OpenCode.
#[derive(Clone)]
pub struct AppHost(Rc<AppHostInner>);

/// Not a `DeliveryRefused`: the deliver line is already in the pipe, so Bridge records `unknown`.
fn answer_timeout(app: App) -> String {
    format!("The {} extension did not answer; delivery may be unknown", app.name())
}

/// Creates one host and its controller handle.
pub fn create_app_host(
    app: App,
    session_id: String,
    title: Option<String>,
    pid: u32,
    send: SendFn,
    wait: Option<Duration>,
) -> (AppHost, AppHostHandle) {
    let inner = Rc::new(AppHostInner {
        app,
        session_id,
        title: title.into(),
        mode: RefCell::new("unknown".into()),
        pid,
        send,
        wait: wait.unwrap_or(app.answer_wait()),
        waiting: RefCell::new(HashMap::new()),
        consumed: RefCell::new(Vec::new()),
        late: RefCell::new(IndexSet::new()),
        state: Cell::new(PiState::Idle),
        latest: RefCell::new(match app {
            App::Pi => LatestInput::None,
            // Until the first `human` or delivery: a send with no known origin could go around in a circle.
            App::Opencode => LatestInput::Unknown,
        }),
        next_run: RefCell::new(None),
        closed: Cell::new(false),
    });
    (AppHost(Rc::clone(&inner)), AppHostHandle(inner))
}

impl AppHostHandle {
    pub fn set_state(&self, next: PiState) {
        // In OpenCode, the last input is the last one in the order of the lines.
        if next == PiState::Working && self.0.app == App::Pi {
            let origin = self.0.next_run.borrow_mut().take();
            *self.0.latest.borrow_mut() = origin.map_or(LatestInput::None, LatestInput::Input);
        }
        self.0.state.set(next);
    }

    fn runtime(&self) -> Runtime {
        let status = if self.0.state.get() == PiState::Working { "busy" } else { "idle" };
        Runtime::new(status, self.0.mode.borrow().clone())
    }

    pub fn set_mode(&self, mode: String) {
        self.0.mode.replace(mode);
    }

    /// Whether the title is a new one.
    pub fn set_title(&self, title: String) -> bool {
        let title = Some(title);
        self.0.title.replace(title.clone()) != title
    }

    /// The last input of the session, which no delivery of this process put there.
    pub fn note_input(&self, id: String) {
        self.0.latest.replace(LatestInput::Input(Input { id, client_id: None }));
    }

    /// `native_id` is the ID that the app gave to the input, if it has one.
    pub fn answer_delivered(&self, id: Option<&str>, native_id: Option<String>) {
        let Some(id) = id else {
            return;
        };
        let waiting = self.0.waiting.borrow_mut().remove(id);
        if waiting.is_none() && !self.0.late.borrow_mut().shift_remove(id) {
            return;
        }
        // Here and not in `deliver`, which goes on later: a send in the next line needs its origin.
        let row = Input { id: native_id.unwrap_or_else(|| id.to_owned()), client_id: Some(id.to_owned()) };
        self.0.consumed.borrow_mut().push(row.clone());
        if self.0.app == App::Opencode {
            self.0.latest.replace(LatestInput::Input(row.clone()));
        }
        if let Some(item) = waiting {
            item.timer.abort();
            let _ = item.tx.send(Ok(row));
        }
    }

    pub fn answer_refused(&self, id: Option<&str>, reason: Option<String>) {
        let reason = reason
            .filter(|reason| !reason.is_empty())
            .unwrap_or_else(|| format!("{} refused the message.", self.0.app.name()));
        self.answer_error(id, DeliveryError::Refused(DeliveryRefused(reason)));
    }

    /// The app gave an error, so nobody knows if the message is in the session.
    pub fn answer_failed(&self, id: Option<&str>) {
        let error = format!("{} failed; delivery may be unknown", self.0.app.name());
        self.answer_error(id, DeliveryError::Failed(io::Error::other(error)));
    }

    fn answer_error(&self, id: Option<&str>, error: DeliveryError) {
        let Some(id) = id else {
            return;
        };
        if let Some(item) = self.0.waiting.borrow_mut().remove(id) {
            item.timer.abort();
            let _ = item.tx.send(Err(error));
            return;
        }
        self.0.late.borrow_mut().shift_remove(id);
    }

    pub fn close(&self) {
        self.0.closed.set(true);
        let pending: Vec<(String, Waiting)> = self.0.waiting.borrow_mut().drain().collect();
        for (_, item) in pending {
            item.timer.abort();
            // Open deliveries end as unknown (plain Error), not DeliveryRefused.
            let _ = item.tx.send(Err(DeliveryError::Failed(io::Error::other(self.0.ended()))));
        }
    }
}

impl AppHostInner {
    fn ended(&self) -> String {
        format!("The {} session ended.", self.app.name())
    }
}

impl Host for AppHost {
    fn entrypoint(&self) -> &'static str {
        self.0.app.entrypoint()
    }

    fn transport(&self) -> io::Result<String> {
        Ok(self.0.app.transport().into())
    }

    fn remote_agent(&self) -> &'static str {
        "claude"
    }

    fn pid(&self) -> u32 {
        self.0.pid
    }

    fn name_base(&self) -> Option<NameBase> {
        let inner = Rc::clone(&self.0);
        Some(Rc::new(move |cwd: &str, _id: &str| {
            bridge_name_base(inner.app.transport(), inner.title.borrow().as_deref(), cwd)
        }))
    }

    fn extra_row(&self) -> IndexMap<Units, Lossless> {
        let mut map = IndexMap::new();
        map.insert(Units::from(self.0.app.session_keys().0), Units::from(self.0.session_id.as_str()).into());
        map
    }

    fn receiver_error(&self) -> &'static str {
        self.0.app.receiver_error()
    }

    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
        let runtime = AppHostHandle(Rc::clone(&self.0)).runtime();
        Box::pin(async move { Ok(runtime) })
    }

    fn inputs(&self, _awaiting: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>> {
        let latest = self.0.latest.borrow().clone();
        let consumed = std::mem::take(&mut *self.0.consumed.borrow_mut());
        Box::pin(async move { Ok(Inputs { latest, consumed, lost: Vec::new(), withdrawn: Vec::new() }) })
    }

    fn deliver(&self, delivery: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>> {
        let inner = Rc::clone(&self.0);
        Box::pin(async move {
            if inner.closed.get() {
                return Err(DeliveryError::Refused(DeliveryRefused(inner.ended())));
            }
            let kind = pi_kind(&delivery.text, delivery.phone);
            let idle = inner.state.get() != PiState::Working;
            let row = Input { id: delivery.input_id.clone(), client_id: Some(delivery.input_id.clone()) };
            if kind != PiKind::Phone || idle {
                *inner.next_run.borrow_mut() = Some(row.clone());
            }

            let (tx, rx) = oneshot::channel();
            let input_id = delivery.input_id.clone();
            let wait_dur = inner.wait;
            let inner_t = Rc::clone(&inner);
            let id_t = input_id.clone();
            let timer = spawn_local(async move {
                sleep(wait_dur).await;
                let Some(item) = inner_t.waiting.borrow_mut().remove(&id_t) else {
                    return;
                };
                {
                    let mut late = inner_t.late.borrow_mut();
                    late.insert(id_t);
                    if late.len() > LATE_KEPT {
                        let _ = late.shift_remove_index(0);
                    }
                }
                let _ = item.tx.send(Err(DeliveryError::Failed(io::Error::other(answer_timeout(inner_t.app)))));
            })
            .abort_handle();

            if let Some(prev) = inner.waiting.borrow_mut().insert(input_id.clone(), Waiting { tx, timer }) {
                prev.timer.abort();
            }
            (inner.send)(ToExtension::Deliver { id: Units::from(input_id.as_str()), kind, text: delivery.text });

            let outcome = match rx.await {
                Ok(res) => res,
                Err(_) => Err(DeliveryError::Failed(io::Error::other(inner.ended()))),
            };
            if let Err(err) = outcome {
                let mut next_run = inner.next_run.borrow_mut();
                if next_run.as_ref() == Some(&row) {
                    *next_run = None;
                }
                return Err(err);
            }

            // A steer joins the current run; any other delivery becomes the origin when its run starts.
            if inner.app == App::Pi && !idle && kind == PiKind::Phone {
                *inner.latest.borrow_mut() = LatestInput::Input(row);
            }
            Ok(Delivered { status: if idle { "started" } else { "steered" }.into(), turn_id: None })
        })
    }
}

/// Configuration for [`run_app_host_io`].
pub struct AppRunConfig {
    pub app: App,
    pub folder: String,
    pub env: Env,
    pub home: String,
    pub platform: Platform,
    pub pid: u32,
    pub answer_wait: Option<Duration>,
    pub handle_signals: bool,
}

impl AppRunConfig {
    /// The file name names the app. The file itself is not read, and OpenCode has none.
    pub fn from_host_path(host_js_path: &str, env: Env, home: String, platform: Platform) -> Self {
        Self {
            app: if basename(host_js_path) == "opencode-host.js" { App::Opencode } else { App::Pi },
            folder: dirname(host_js_path).to_owned(),
            env,
            home,
            platform,
            pid: std::process::id(),
            answer_wait: None,
            handle_signals: true,
        }
    }
}

/// The state of one helper process.
struct Shared {
    app: App,
    config_dir: String,
    state_dir: String,
    env: Env,
    platform: Platform,
    pid: u32,
    answer_wait: Option<Duration>,
    host: RefCell<Option<AppHostHandle>>,
    bridge: RefCell<Option<Bridge>>,
    session_id: RefCell<String>,
    reason: RefCell<String>,
    /// The open calls, for a `cancel`.
    calls: RefCell<HashMap<Units, AbortController>>,
    start_started: Cell<bool>,
    start_done: Cell<bool>,
    start_notify: Notify,
    stopping: Cell<bool>,
    /// The Bridge is closed, and the process can end.
    stopped: Notify,
}

impl Shared {
    /// Waits for the end of the start, good or bad.
    async fn started(&self) {
        if self.start_started.get() && !self.start_done.get() {
            self.start_notify.notified().await;
        }
    }

    async fn start(&self, thread_id: &str, host: AppHost, cwd: Option<Units>) -> io::Result<()> {
        if self.app == App::Opencode {
            // Codex and Pi clean up their own rows; a killed OpenCode helper has nobody else.
            let _ = remove_stale_receivers(&self.config_dir, None, self.app.entrypoint()).await;
        }
        let bridge =
            Bridge::with_env(thread_id, &self.config_dir, &self.state_dir, "", Rc::new(host), self.env.clone())?;
        let sockets = if self.platform.is_windows() { String::new() } else { bridge_socket_directory(&self.env)? };
        let cwd = match cwd {
            Some(cwd) => cwd.to_string_lossy(),
            None => current_dir()?,
        };
        if let Err(error) = bridge.start(&sockets, &cwd, None).await {
            let _ = bridge.close().await;
            return Err(error);
        }
        self.bridge.replace(Some(bridge));
        Ok(())
    }

    /// The text of a tool for the model, or of a phone call for the extension.
    async fn answer_call(&self, tool: &Units, args: Lossless, signal: &AbortSignal) -> Result<Units, String> {
        let bridge = self.bridge.borrow().clone().filter(|_| !self.stopping.get());
        let is_opencode = self.app == App::Opencode && !self.stopping.get();
        let text = |value: Lossless| Units::from(js::stringify_lossless(&value).as_str());
        let failed = |error: io::Error| error.to_string();
        match (tool.to_string_lossy().as_str(), bridge) {
            (name @ ("phone_check" | "phone_approval" | "phone_question"), _) if is_opencode => {
                Ok(text(self.ask_phone(name, args, signal).await))
            }
            // The list needs no receiver of its own.
            ("list_sessions", bridge) if bridge.is_some() || is_opencode => {
                let input = LIST_SESSIONS_INPUT.parse(Some(&args)).map_err(failed)?;
                let caller = match bridge {
                    Some(bridge) => bridge.thread_id().to_owned(),
                    None => open_code_bridge_id(&self.session_id.borrow()),
                };
                let rows = list_sessions(&caller, &self.config_dir, units_of(&input, "nameContains"), &self.env).await;
                Ok(text(Lossless::Array(rows.map_err(failed)?)))
            }
            (_, None) => Err(unavailable(&self.reason.borrow())),
            ("send_message", Some(bridge)) => {
                let result = send_message(&args, move || Ok(bridge)).await.map_err(|error| error.to_string())?;
                Ok(text(result.to_lossless()))
            }
            ("status", Some(bridge)) => {
                let mut status = status_brief(&bridge).map_err(failed)?;
                if let Lossless::Object(status) = &mut status {
                    let session_id = Units::from(self.session_id.borrow().as_str());
                    status.insert(self.app.session_keys().1.into(), session_id.into());
                    status.insert("registered".into(), Lossless::Bool(true));
                }
                Ok(text(status))
            }
            _ => Err(tool.between("Unknown tool: ", ".").to_string_lossy()),
        }
    }

    /// Asks the engine, which has the phones: `phone_check` gives a boolean, and the others give an answer or `null`.
    async fn ask_phone(&self, tool: &str, args: Lossless, signal: &AbortSignal) -> Lossless {
        const PROVIDER: &str = "opencode";
        let engine = engine_runtime(&self.env, self.platform);
        let session = self.session_id.borrow().clone();
        match tool {
            "phone_check" => {
                let Some(engine) = engine else { return Lossless::Bool(false) };
                let body = json!({ "provider": PROVIDER, "sessionKey": session, "checkApproval": true }).into();
                let request = EngineRequest { is_post: true, body: Some(&body), timeout: None, signal: Some(signal) };
                let reply = engine_request(&engine, "/api/agent/wait", request).await;
                Lossless::Bool(reply.is_ok_and(|reply| reply.get("wait") == Some(&Lossless::Bool(true))))
            }
            "phone_approval" => {
                let card = shown_card(args);
                match wait_for_decision(engine.as_ref(), PROVIDER, &session, card, signal, RETRY_DELAY).await {
                    Some(Decision::Allow) => json!({ "decision": "allow" }).into(),
                    Some(Decision::AllowAlways) => json!({ "decision": "allow_always" }).into(),
                    Some(Decision::Deny { note: None }) => json!({ "decision": "deny" }).into(),
                    Some(Decision::Deny { note: Some(note) }) => Lossless::Object(
                        [("decision".into(), Units::from("deny").into()), ("note".into(), note.into())].into(),
                    ),
                    None => Lossless::Null,
                }
            }
            _ => {
                let answer = wait_for_question(engine.as_ref(), PROVIDER, &session, args, signal).await;
                answer.unwrap_or(Lossless::Null)
            }
        }
    }
}

/// The approval card without the characters that can make a command look like another one.
fn shown_card(mut card: Lossless) -> Lossless {
    if let Lossless::Object(card) = &mut card
        && let Some(Lossless::Array(items)) = card.get_mut(&Units::from("display"))
    {
        for item in items {
            if let Lossless::Object(item) = item
                && let Some(Lossless::String(text)) = item.get_mut(&Units::from("text"))
            {
                *text = shown(text, MAX_DISPLAY_TEXT);
            }
        }
    }
    card
}

/// Runs the protocol loop over an arbitrary reader and synchronous output callback.
/// Exits cleanly (`Ok(0)`) on `shutdown`, stdin EOF, stdout write failure, or first SIGINT/SIGTERM.
pub async fn run_app_host_io<R>(
    config: AppRunConfig,
    mut reader: R,
    write: Rc<dyn Fn(&str)>,
    on_write_error: Option<Arc<Notify>>,
) -> io::Result<i32>
where
    R: AsyncRead + Unpin + 'static,
{
    let app = config.app;
    let fallback = app.state_dir(&config.env, &config.home, config.platform);
    let plugin = read_plugin_config(&config.folder, &fallback, &config.env);
    let shared = Rc::new(Shared {
        app,
        config_dir: plugin.claude_config_dir,
        state_dir: plugin.state_dir,
        env: config.env,
        platform: config.platform,
        pid: config.pid,
        answer_wait: config.answer_wait,
        host: RefCell::new(None),
        bridge: RefCell::new(None),
        session_id: RefCell::new(String::new()),
        reason: RefCell::new(format!("The {} session did not start the ASB receiver", app.name())),
        calls: RefCell::new(HashMap::new()),
        start_started: Cell::new(false),
        start_done: Cell::new(false),
        start_notify: Notify::new(),
        stopping: Cell::new(false),
        stopped: Notify::new(),
    });

    let trigger_shutdown: Rc<dyn Fn()> = Rc::new({
        let sh = Rc::clone(&shared);
        move || {
            if sh.stopping.replace(true) {
                return;
            }
            // At once, so an answer in the next line comes too late.
            if let Some(ref h) = *sh.host.borrow() {
                h.close();
            }
            let sh_task = Rc::clone(&sh);
            spawn_local(async move {
                sh_task.started().await;
                let bridge = sh_task.bridge.borrow_mut().take();
                if let Some(b) = bridge {
                    let _ = b.close().await;
                }
                sh_task.stopped.notify_one();
            });
        }
    });

    let send_fn: SendFn = Rc::new(move |msg: ToExtension| {
        write(&encode_to_extension(&msg));
    });

    let ext_err_handle = on_write_error.map(|notify| {
        let sd = Rc::clone(&trigger_shutdown);
        spawn_local(async move {
            notify.notified().await;
            sd();
        })
        .abort_handle()
    });

    let signal_handles = install_once_signals(config.handle_signals, Rc::clone(&trigger_shutdown));

    let mut line_reader = LineReader::default();
    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    let mut call_handles: Vec<JoinHandle<()>> = Vec::new();

    let handle_message = |msg: ToHost, started: &mut Vec<LocalFuture<'static, ()>>| {
        let host = shared.host.borrow().clone();
        match (msg, host) {
            (ToHost::Hello { session_id, cwd, title }, _) => {
                if shared.start_started.replace(true) {
                    return;
                }
                let sh = Rc::clone(&shared);
                let send = Rc::clone(&send_fn);
                *sh.session_id.borrow_mut() = session_id.clone();
                // Before the task, so a shutdown in the next line closes this host too, and it refuses each delivery.
                let start = app.thread_id(&session_id).map(|thread_id| {
                    let title = title.map(|title| title.to_string_lossy());
                    let (host, handle) =
                        create_app_host(app, session_id, title, sh.pid, Rc::clone(&send), sh.answer_wait);
                    sh.host.replace(Some(handle));
                    (thread_id, host)
                });
                spawn_local(async move {
                    let result = match start {
                        Some((thread_id, host)) => {
                            sleep(START_PAUSE).await;
                            sh.start(&thread_id, host, cwd).await
                        }
                        None => Err(io::Error::other(format!("This {} session ID is not a UUID", app.name()))),
                    };
                    let mut reason = String::new();
                    if let Err(error) = result {
                        reason = Some(error.to_string())
                            .filter(|reason| !reason.is_empty())
                            .unwrap_or_else(|| app.receiver_error().to_owned());
                        sh.reason.replace(reason.clone());
                    }
                    send(ToExtension::Ready);
                    send(ToExtension::Status { receiver: reason.is_empty(), reason: Units::from(reason.as_str()) });
                    sh.start_done.set(true);
                    sh.start_notify.notify_waiters();
                });
            }
            (ToHost::Shutdown, _) => trigger_shutdown(),
            (ToHost::Cancel { id }, _) => {
                if let Some(call) = shared.calls.borrow_mut().remove(&id) {
                    call.abort();
                }
            }
            (ToHost::Call { id, tool, args }, _) => {
                let sh = Rc::clone(&shared);
                let send = Rc::clone(&send_fn);
                let controller = AbortController::default();
                let signal = controller.signal();
                shared.calls.borrow_mut().insert(id.clone(), controller);
                started.push(Box::pin(async move {
                    sh.started().await;
                    let args = args
                        .filter(|args| *args != Lossless::Null)
                        .unwrap_or_else(|| Lossless::Object(IndexMap::new()));
                    let (ok, text) = match sh.answer_call(&tool, args, &signal).await {
                        Ok(text) => (true, text),
                        Err(text) => (false, Units::from(text.as_str())),
                    };
                    sh.calls.borrow_mut().remove(&id);
                    send(ToExtension::Result { id, ok, text });
                }));
            }
            (_, None) => {}
            (ToHost::Human { id }, Some(host)) => host.note_input(id),
            (ToHost::Delivered { id, native_id }, Some(host)) => host.answer_delivered(id.as_deref(), native_id),
            (ToHost::Refused { id, reason }, Some(host)) => host.answer_refused(id.as_deref(), reason),
            (ToHost::Failed { id }, Some(host)) => host.answer_failed(id.as_deref()),
            (ToHost::State { state, mode, title }, Some(host)) => {
                // At once, so a delivery during the start finds the right state.
                host.set_state(state);
                if let Some(mode) = mode {
                    host.set_mode(mode);
                }
                let is_renamed = title.is_some_and(|title| host.set_title(title.to_string_lossy()));
                let sh = Rc::clone(&shared);
                started.push(Box::pin(async move {
                    sh.started().await;
                    let bridge = sh.bridge.borrow().clone();
                    if let Some(bridge) = bridge
                        && !sh.stopping.get()
                        && let Ok(Some(update)) = bridge.update_runtime(&host.runtime(), is_renamed)
                    {
                        update.await;
                    }
                }));
            }
            (ToHost::Waits(waits), Some(_)) => {
                let sh = Rc::clone(&shared);
                started.push(Box::pin(async move {
                    sh.started().await;
                    if let Some(bridge) = sh.bridge.borrow().as_ref()
                        && bridge.set_waits(&waits).is_err()
                    {
                        log_error("The open approvals and questions were not saved.");
                    }
                }));
            }
        }
    };

    let mut has_input = true;
    loop {
        // The input counts until the end, so a call during the shutdown gets its answer.
        let count = tokio::select! {
            biased;
            () = shared.stopped.notified() => break,
            count = reader.read(&mut buf), if has_input => count.unwrap_or(0),
        };
        // The last line can have no line end.
        let lines = line_reader.push(if count == 0 { b"\n" } else { &buf[..count] });
        let mut started = Vec::new();
        for message in lines.iter().filter_map(|line| parse_to_host(line)) {
            handle_message(message, &mut started);
        }
        if count == 0 {
            has_input = false;
            trigger_shutdown();
        }
        // Before the next read, which can be the end of the app: a call up to here still sends its message.
        call_handles.retain(|h| !h.is_finished());
        for mut call in started {
            if call.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending() {
                call_handles.push(spawn_local(call));
            }
        }
    }

    // Abort remaining open tool calls immediately after shutdown completes.
    for h in call_handles {
        h.abort();
    }
    if let Some(h) = ext_err_handle {
        h.abort();
    }
    for h in signal_handles {
        h.abort();
    }
    Ok(0)
}

/// Production CLI entrypoint for a helper process (`<helper> <folder>/host.js` for Pi, `<helper> <folder>/opencode-host.js` for OpenCode). End the program with `program::exit` and without
/// `program::finish`, which waits for an app that reads nothing.
pub async fn run_app_cli(host_js_path: &str) -> i32 {
    let env = current_env();
    let platform = Platform::CURRENT;
    let home = match home_dir() {
        Ok(h) => h,
        Err(err) => {
            log_error(&err.to_string());
            return 1;
        }
    };
    let config = AppRunConfig::from_host_path(host_js_path, env, home, platform);
    let stdout_err = Arc::new(Notify::new());
    let err_notify = Arc::clone(&stdout_err);
    let write: Rc<dyn Fn(&str)> = Rc::new(move |text| {
        let notify = Arc::clone(&err_notify);
        write_or_else(Stream::Stdout, text, move |_| {
            notify.notify_one();
        });
    });
    match run_app_host_io(config, StdinReader::spawn(), write, Some(stdout_err)).await {
        Ok(code) => code,
        Err(err) => {
            log_error(&err.to_string());
            1
        }
    }
}
