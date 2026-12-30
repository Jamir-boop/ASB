//! The ASB Pi extension sidecar host and stdio loop (`bridge/src/pi-host.ts`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Waker};
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::limits::CONNECTOR_LINE;
use asb_core::path::{current_dir, dirname};
use asb_core::platform::{Env, Platform, current_env, home_dir};
use asb_core::platform_paths::pi_bridge_state_dir;
use asb_core::program::{Stream, log_error, write_or_else};
use indexmap::IndexMap;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::sync::{Notify, oneshot};
use tokio::task::{AbortHandle, JoinHandle, spawn_local};
use tokio::time::sleep;

use crate::bridge::Bridge;
use crate::codex_hook::install_once_signals;
use crate::delivery::DeliveryRefused;
use crate::host::{Delivered, Delivery, DeliveryError, Host, Input, Inputs, LatestInput, LocalFuture, Runtime};
use crate::mcp::StdinReader;
use crate::peer::{NameBase, bridge_name_base};
use crate::platform::bridge_socket_directory;
use crate::plugin_config::read_plugin_config;
use crate::tools::{LIST_SESSIONS_INPUT, list_sessions, send_message, status_brief};
use crate::zod::{self, units_of};

use super::protocol::{
    LineReader, PiKind, PiState, ToExtension, ToHost, encode_to_extension, parse_to_host, unavailable,
};

pub const PI_RECEIVER_ERROR: &str = "This Pi session has no active ASB receiver. The ASB Pi extension starts it when the session starts. No tool restarts it.";
/// Not a `DeliveryRefused`: the deliver line is already in the pipe, so Bridge records `unknown`.
pub const PI_ANSWER_TIMEOUT: &str = "The Pi extension did not answer; delivery may be unknown";
const DEFAULT_ANSWER_WAIT: Duration = Duration::from_millis(10_000);
const LATE_KEPT: usize = 500;
const READ_CHUNK_BYTES: usize = 64 * 1024;
/// The program of 1.26.0 loads in about 50 ms. A Pi session that ends or changes in this time ended before the waiting messages went out, so their
/// senders got a receipt. Without this pause, the messages would go to a Pi that no longer reads.
const START_PAUSE: Duration = Duration::from_millis(50);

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
    tx: oneshot::Sender<Result<(), DeliveryError>>,
    timer: AbortHandle,
}

struct PiHostInner {
    session_id: String,
    title: Option<String>,
    pid: u32,
    send: SendFn,
    wait: Duration,
    waiting: RefCell<HashMap<String, Waiting>>,
    consumed: RefCell<Vec<Input>>,
    late: RefCell<IndexMap<String, Input>>,
    state: Cell<PiState>,
    latest: RefCell<LatestInput>,
    next_run: RefCell<Option<Input>>,
    closed: Cell<bool>,
}

/// Controller handle returned by [`create_pi_host`] alongside the [`Host`] implementation.
#[derive(Clone)]
pub struct PiHostHandle(Rc<PiHostInner>);

/// [`Host`] implementation for one Pi session.
#[derive(Clone)]
pub struct PiHost(Rc<PiHostInner>);

/// Creates one Pi host and its controller handle (`createPiHost` in `pi-host.ts`).
pub fn create_pi_host(
    session_id: String,
    title: Option<String>,
    pid: u32,
    send: SendFn,
    wait: Option<Duration>,
) -> (PiHost, PiHostHandle) {
    let inner = Rc::new(PiHostInner {
        session_id,
        title,
        pid,
        send,
        wait: wait.unwrap_or(DEFAULT_ANSWER_WAIT),
        waiting: RefCell::new(HashMap::new()),
        consumed: RefCell::new(Vec::new()),
        late: RefCell::new(IndexMap::new()),
        state: Cell::new(PiState::Idle),
        latest: RefCell::new(LatestInput::None),
        next_run: RefCell::new(None),
        closed: Cell::new(false),
    });
    (PiHost(Rc::clone(&inner)), PiHostHandle(inner))
}

impl PiHostHandle {
    pub fn set_state(&self, next: PiState) {
        if next == PiState::Working {
            let origin = self.0.next_run.borrow_mut().take();
            *self.0.latest.borrow_mut() = origin.map_or(LatestInput::None, LatestInput::Input);
        }
        self.0.state.set(next);
    }

    pub fn answer_delivered(&self, id: Option<&str>) {
        let Some(id) = id else {
            return;
        };
        if let Some(item) = self.0.waiting.borrow_mut().remove(id) {
            item.timer.abort();
            let _ = item.tx.send(Ok(()));
            return;
        }
        if let Some(row) = self.0.late.borrow_mut().shift_remove(id) {
            self.0.consumed.borrow_mut().push(row);
        }
    }

    pub fn answer_refused(&self, id: Option<&str>, reason: Option<String>) {
        let Some(id) = id else {
            return;
        };
        if let Some(item) = self.0.waiting.borrow_mut().remove(id) {
            item.timer.abort();
            let msg = reason.filter(|r| !r.is_empty()).unwrap_or_else(|| "Pi refused the message.".to_owned());
            let _ = item.tx.send(Err(DeliveryError::Refused(DeliveryRefused(msg))));
            return;
        }
        self.0.late.borrow_mut().shift_remove(id);
    }

    pub fn close(&self) {
        self.0.closed.set(true);
        let pending: Vec<(String, Waiting)> = self.0.waiting.borrow_mut().drain().collect();
        for (_, item) in pending {
            item.timer.abort();
            // Open deliveries end as unknown (plain Error), not DeliveryRefused (BRH-324).
            let _ = item.tx.send(Err(DeliveryError::Failed(io::Error::other("The Pi session ended."))));
        }
    }
}

impl Host for PiHost {
    fn entrypoint(&self) -> &'static str {
        "pi-asb-bridge"
    }

    fn transport(&self) -> io::Result<String> {
        Ok("pi".into())
    }

    fn remote_agent(&self) -> &'static str {
        "claude"
    }

    fn pid(&self) -> u32 {
        self.0.pid
    }

    fn name_base(&self) -> Option<NameBase> {
        let title = self.0.title.clone();
        Some(Rc::new(move |cwd: &str, _id: &str| bridge_name_base("pi", title.as_deref(), cwd)))
    }

    fn extra_row(&self) -> IndexMap<Units, Lossless> {
        let mut map = IndexMap::new();
        map.insert(Units::from("piSessionId"), Units::from(self.0.session_id.as_str()).into());
        map
    }

    fn receiver_error(&self) -> &'static str {
        PI_RECEIVER_ERROR
    }

    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
        let status = if self.0.state.get() == PiState::Working { "busy" } else { "idle" };
        Box::pin(async move { Ok(Runtime::new(status, "unknown")) })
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
                return Err(DeliveryError::Refused(DeliveryRefused("The Pi session ended.".into())));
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
            let row_t = row.clone();
            let id_t = input_id.clone();
            let timer = spawn_local(async move {
                sleep(wait_dur).await;
                let Some(item) = inner_t.waiting.borrow_mut().remove(&id_t) else {
                    return;
                };
                {
                    let mut late = inner_t.late.borrow_mut();
                    late.insert(id_t, row_t);
                    if late.len() > LATE_KEPT {
                        let _ = late.shift_remove_index(0);
                    }
                }
                let _ = item.tx.send(Err(DeliveryError::Failed(io::Error::other(PI_ANSWER_TIMEOUT))));
            })
            .abort_handle();

            if let Some(prev) = inner.waiting.borrow_mut().insert(input_id.clone(), Waiting { tx, timer }) {
                prev.timer.abort();
            }
            (inner.send)(ToExtension::Deliver { id: Units::from(input_id.as_str()), kind, text: delivery.text });

            let outcome = match rx.await {
                Ok(res) => res,
                Err(_) => Err(DeliveryError::Failed(io::Error::other("The Pi session ended."))),
            };
            if let Err(err) = outcome {
                let mut next_run = inner.next_run.borrow_mut();
                if next_run.as_ref() == Some(&row) {
                    *next_run = None;
                }
                return Err(err);
            }

            inner.consumed.borrow_mut().push(row.clone());
            // A steer joins the current run; any other delivery becomes the origin when its run starts.
            if !idle && kind == PiKind::Phone {
                *inner.latest.borrow_mut() = LatestInput::Input(row);
            }
            Ok(Delivered { status: if idle { "started" } else { "steered" }.into(), turn_id: None })
        })
    }
}

/// Configuration for [`run_pi_host_io`].
pub struct PiRunConfig {
    pub folder: String,
    pub env: Env,
    pub home: String,
    pub platform: Platform,
    pub pid: u32,
    pub answer_wait: Option<Duration>,
    pub handle_signals: bool,
}

impl PiRunConfig {
    pub fn from_host_path(host_js_path: &str, env: Env, home: String, platform: Platform) -> Self {
        Self {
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

/// Runs the Pi sidecar protocol loop over an arbitrary reader and synchronous output callback.
/// Exits cleanly (`Ok(0)`) on `shutdown`, stdin EOF, stdout write failure, or first SIGINT/SIGTERM.
pub async fn run_pi_host_io<R>(
    config: PiRunConfig,
    mut reader: R,
    write: Rc<dyn Fn(&str)>,
    on_write_error: Option<Arc<Notify>>,
) -> io::Result<i32>
where
    R: AsyncRead + Unpin + 'static,
{
    let plugin = read_plugin_config(
        &config.folder,
        &pi_bridge_state_dir(&config.env, &config.home, config.platform),
        &config.env,
    );

    struct Shared {
        plugin_claude_dir: String,
        plugin_state_dir: String,
        env: Env,
        platform: Platform,
        pid: u32,
        answer_wait: Option<Duration>,
        pi_host: RefCell<Option<(PiHost, PiHostHandle)>>,
        bridge: RefCell<Option<Bridge>>,
        session_id: RefCell<String>,
        reason: RefCell<String>,
        start_started: Cell<bool>,
        start_done: Cell<bool>,
        start_notify: Notify,
        stopping: Cell<bool>,
        /// The Bridge is closed, and the process can end.
        stopped: Notify,
    }

    let shared = Rc::new(Shared {
        plugin_claude_dir: plugin.claude_config_dir,
        plugin_state_dir: plugin.state_dir,
        env: config.env,
        platform: config.platform,
        pid: config.pid,
        answer_wait: config.answer_wait,
        pi_host: RefCell::new(None),
        bridge: RefCell::new(None),
        session_id: RefCell::new(String::new()),
        reason: RefCell::new("The Pi session did not start the ASB receiver".into()),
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
            // At once, so an answer in the next line comes too late, as in 1.26.0.
            if let Some((_, ref h)) = *sh.pi_host.borrow() {
                h.close();
            }
            let sh_task = Rc::clone(&sh);
            spawn_local(async move {
                if sh_task.start_started.get() && !sh_task.start_done.get() {
                    sh_task.start_notify.notified().await;
                }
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

    let handle_message = |msg: ToHost, started: &mut Vec<LocalFuture<'static, ()>>| match msg {
        ToHost::Hello { session_id, cwd, title } => {
            if shared.start_started.replace(true) {
                return;
            }
            let sh = Rc::clone(&shared);
            let send = Rc::clone(&send_fn);
            *sh.session_id.borrow_mut() = session_id.clone();
            // Before the task, so a shutdown in the next line closes this host too, and it refuses each delivery.
            let pi_host = zod::uuid().fit(&Units::from(session_id.as_str()).into()).map(|_| {
                let title = title.map(|title| title.to_string_lossy());
                let (pi_host, handle) =
                    create_pi_host(session_id.clone(), title, sh.pid, Rc::clone(&send), sh.answer_wait);
                sh.pi_host.replace(Some((pi_host.clone(), handle)));
                pi_host
            });
            spawn_local(async move {
                if let Some(pi_host) = pi_host {
                    sleep(START_PAUSE).await;
                    let start_res: io::Result<Bridge> = async {
                        let bridge = Bridge::with_env(
                            &session_id,
                            &sh.plugin_claude_dir,
                            &sh.plugin_state_dir,
                            "",
                            Rc::new(pi_host),
                            sh.env.clone(),
                        )?;
                        let sock_dir =
                            if sh.platform.is_windows() { String::new() } else { bridge_socket_directory(&sh.env)? };
                        let resolved_cwd = match cwd {
                            Some(u) => u.to_string_lossy(),
                            None => current_dir()?,
                        };
                        if let Err(err) = bridge.start(&sock_dir, &resolved_cwd, None).await {
                            let _ = bridge.close().await;
                            return Err(err);
                        }
                        Ok(bridge)
                    }
                    .await;
                    match start_res {
                        Ok(b) => {
                            sh.bridge.replace(Some(b));
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            *sh.reason.borrow_mut() = if msg.is_empty() { PI_RECEIVER_ERROR.to_owned() } else { msg };
                        }
                    }
                } else {
                    *sh.reason.borrow_mut() = "This Pi session ID is not a UUID".into();
                }
                let ok = sh.bridge.borrow().is_some();
                let reason = if ok { String::new() } else { sh.reason.borrow().clone() };
                send(ToExtension::Ready);
                send(ToExtension::Status { receiver: ok, reason: Units::from(reason.as_str()) });
                sh.start_done.set(true);
                sh.start_notify.notify_waiters();
            });
        }
        ToHost::Delivered { id } => {
            if let Some((_, ref h)) = *shared.pi_host.borrow() {
                h.answer_delivered(id.as_deref());
            }
        }
        ToHost::Refused { id, reason } => {
            if let Some((_, ref h)) = *shared.pi_host.borrow() {
                h.answer_refused(id.as_deref(), reason);
            }
        }
        ToHost::Shutdown => {
            trigger_shutdown();
        }
        ToHost::State(state) => {
            let sh = Rc::clone(&shared);
            started.push(Box::pin(async move {
                if sh.start_started.get() && !sh.start_done.get() {
                    sh.start_notify.notified().await;
                }
                if let Some((_, ref h)) = *sh.pi_host.borrow() {
                    h.set_state(state);
                }
                let pair = sh.pi_host.borrow().as_ref().map(|(p, _)| p.clone()).zip(sh.bridge.borrow().clone());
                if let Some((pi_host, bridge)) = pair
                    && !sh.stopping.get()
                    && let Ok(rt) = pi_host.runtime().await
                    && let Ok(Some(fut)) = bridge.update_runtime(&rt, false)
                {
                    fut.await;
                }
            }));
        }
        ToHost::Call { id, tool, args } => {
            let sh = Rc::clone(&shared);
            let send = Rc::clone(&send_fn);
            started.push(Box::pin(async move {
                if sh.start_started.get() && !sh.start_done.get() {
                    sh.start_notify.notified().await;
                }
                let active = sh.bridge.borrow().clone();
                let (ok, text): (bool, Units) = match active {
                    Some(active) if !sh.stopping.get() => {
                        let args_val = match args {
                            None | Some(Lossless::Null) => Lossless::Object(IndexMap::new()),
                            Some(v) => v,
                        };
                        match tool.to_string_lossy().as_str() {
                            "list_sessions" if tool == Units::from("list_sessions") => {
                                match LIST_SESSIONS_INPUT.parse(Some(&args_val)) {
                                    Err(err) => (false, Units::from(err.to_string().as_str())),
                                    Ok(parsed) => {
                                        let name_contains = units_of(&parsed, "nameContains");
                                        match list_sessions(
                                            active.thread_id(),
                                            active.config_dir(),
                                            name_contains,
                                            &sh.env,
                                        )
                                        .await
                                        {
                                            Ok(rows) => (
                                                true,
                                                Units::from(js::stringify_lossless(&Lossless::Array(rows)).as_str()),
                                            ),
                                            Err(err) => (false, Units::from(err.to_string().as_str())),
                                        }
                                    }
                                }
                            }
                            "send_message" if tool == Units::from("send_message") => {
                                let active_c = active.clone();
                                match send_message(&args_val, move || Ok(active_c)).await {
                                    Ok(res) => (true, Units::from(js::stringify_lossless(&res.to_lossless()).as_str())),
                                    Err(err) => (false, Units::from(err.to_string().as_str())),
                                }
                            }
                            "status" if tool == Units::from("status") => match status_brief(&active) {
                                Ok(Lossless::Object(mut map)) => {
                                    let sid = sh.session_id.borrow().clone();
                                    map.insert(Units::from("piSessionId"), Units::from(sid.as_str()).into());
                                    map.insert(Units::from("registered"), Lossless::Bool(true));
                                    (true, Units::from(js::stringify_lossless(&Lossless::Object(map)).as_str()))
                                }
                                Ok(other) => (true, Units::from(js::stringify_lossless(&other).as_str())),
                                Err(err) => (false, Units::from(err.to_string().as_str())),
                            },
                            _ => (false, tool.between("Unknown tool: ", ".")),
                        }
                    }
                    _ => (false, Units::from(unavailable(&sh.reason.borrow()).as_str())),
                };
                send(ToExtension::Result { id, ok, text });
            }));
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
        // Before the next read, which can be the end of Pi: as in 1.26.0, a call up to here still sends its message.
        call_handles.retain(|h| !h.is_finished());
        for mut call in started {
            if call.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending() {
                call_handles.push(spawn_local(call));
            }
        }
    }

    // Abort remaining open tool calls immediately after shutdown completes (matching `exit(0)` in pi-host.ts).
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

/// Production CLI entrypoint for the Pi extension helper (`<helper> <folder>/host.js`). End the program with `program::exit` and without
/// `program::finish`: 1.26.0 has `process.exit(0)` there, which does not wait for a Pi that reads nothing.
pub async fn run_pi_cli(host_js_path: &str) -> i32 {
    let env = current_env();
    let platform = Platform::CURRENT;
    let home = match home_dir() {
        Ok(h) => h,
        Err(err) => {
            log_error(&err.to_string());
            return 1;
        }
    };
    let config = PiRunConfig::from_host_path(host_js_path, env, home, platform);
    let stdout_err = Arc::new(Notify::new());
    let err_notify = Arc::clone(&stdout_err);
    let write: Rc<dyn Fn(&str)> = Rc::new(move |text| {
        let notify = Arc::clone(&err_notify);
        write_or_else(Stream::Stdout, text, move |_| {
            notify.notify_one();
        });
    });
    match run_pi_host_io(config, StdinReader::spawn(), write, Some(stdout_err)).await {
        Ok(code) => code,
        Err(err) => {
            log_error(&err.to_string());
            1
        }
    }
}
