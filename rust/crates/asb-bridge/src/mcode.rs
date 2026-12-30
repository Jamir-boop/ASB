//! MiniMax Code (mcode) binding, store fallback, Windows Terminal metadata, MCP server, and detached keeper runner.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use asb_core::agy::records::{AgyRecord, AgyState};
use asb_core::focus::{ProcessIdentity, read_proc};
use asb_core::js::{self, Lossless, Units};
use asb_core::mcode::console::{
    HELPER_TIMEOUT, HelperOutcome, mcode_message_input, run_console_helper, run_helper_program,
};
use asb_core::mcode::live::{
    MCODE_ENDED, is_mcode_session_id, is_mcode_wt_session, is_mcode_wt_window, mcode_bridge_id, mcode_data_dir,
    mcode_process, mcode_records_dir, mcode_store_file, mcode_windows_process, mcode_wt_file, read_mcode_records,
};
use asb_core::mcode::mailbox::mcode_mailbox_dir;
use asb_core::path::{current_dir, dirname, join};
use asb_core::platform::{Env, Platform, current_env, env_text, home_dir};
use asb_core::platform_paths::find_executable;
use asb_core::process::{random_uuid, run_command};
use asb_core::program::{exit, log_error};
use asb_core::runtime_text::{bun, uninterrupted};
use asb_core::safe_file::write_new_file;
use indexmap::IndexMap;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::task::{AbortHandle, spawn_local};
use tokio::time::{MissedTickBehavior, interval};

use crate::agy::{InstalledFn, ReadRecordsFn};
use crate::bridge::Bridge;
use crate::host::Host;
use crate::keeper::{
    KeeperFile, KeeperIdentity, KeeperOwner, StartOfFn, default_start_of, mcode_state, parse_keeper_parent,
};
use crate::mcp::{StdinReader, StdoutWriter};
use crate::peer::peers;
use crate::platform::{parse_json, rename};
use crate::terminal_host::host::{
    ConsoleInputFn, ExecFn, FocusFn, MCODE_RECEIVER_ERROR, NowFn, TerminalHost, TerminalHostConfig, WaitFn,
    agy_runtime, clean_agy_mailbox,
};
use crate::terminal_host::screen::Provider;
use crate::terminal_host::tools::{
    BoundBridge, SharedPoll, TerminalServerSpec, TerminalToolTexts, config_directory, matching_records,
    run_terminal_server_io, select_bound_record, socket_directory,
};

pub const MCODE_NO_RECORD: &str =
    "ASB has no mcode hook record for this process. The ASB mcode hook writes its first record on the first turn.";

const MCODE_TOOL_TEXTS: TerminalToolTexts = TerminalToolTexts {
    changed_nothing_sent: "The MiniMax Code session changed. Nothing sent.",
    no_elicitation: "This mcode client cannot show an ASB inbox policy dialog.",
    changed_no_policy: "The MiniMax Code session changed. No policy changed.",
};

/// Checks mcode's read-only SQLite runtime store for an interrupted turn that emitted no Stop hook.
pub fn ended_in_store(file: &str, record: &AgyRecord, now: f64) -> bool {
    let Ok(store) =
        Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
    else {
        return false;
    };
    if store.busy_timeout(Duration::ZERO).is_err() {
        return false;
    }
    let row: Option<(Option<String>, Option<f64>)> = store
        .query_row(
            "select status, updated_at_ms as at from local_runtime_sessions where session_id = ?1",
            [&record.conversation_id],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<f64>>(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    drop(store);
    let Some((Some(status), at)) = row else {
        return false;
    };
    let at = at.unwrap_or(0.0);
    MCODE_ENDED.contains(&status.as_str())
        && now - at >= 1000.0
        && (at > record.state_at_ms || now - record.state_at_ms >= 60_000.0)
}

/// Writes `<records_dir>/<id>.wt.json` atomically with mode 0600 when `ASB_MCODE_WT_WINDOW` or `WT_SESSION` is valid.
pub fn write_wt(dir: &str, id: &str, identity: &KeeperIdentity, env: &Env) {
    let wt_window = Some(env_text(env, "ASB_MCODE_WT_WINDOW")).filter(|v| is_mcode_wt_window(v));
    let wt_session = Some(env_text(env, "WT_SESSION")).filter(|v| is_mcode_wt_session(v));
    if wt_window.is_none() && wt_session.is_none() {
        return;
    }
    let file = mcode_wt_file(dir, id);
    let temp = format!("{file}.{}.tmp", random_uuid());
    let mut obj = IndexMap::new();
    obj.insert("agyPid".into(), Lossless::Number(f64::from(identity.agy_pid)));
    obj.insert("agyStartTicks".into(), Units::from(identity.agy_start_ticks.as_str()).into());
    if let Some(w) = wt_window {
        obj.insert("wtWindow".into(), Units::from(w).into());
    }
    if let Some(s) = wt_session {
        obj.insert("wtSession".into(), Units::from(s).into());
    }
    let body = js::stringify_lossless(&Lossless::Object(obj));
    let _ = write_new_file(&temp, body.as_bytes(), 0o600).and_then(|()| rename(&temp, &file));
    let _ = bun::remove_file_sync(&temp, true);
}

/// Default Windows console helper callback that runs `asb-console-input.ps1` next to `bundle_path`.
pub fn default_console_input(bundle_path: &str, env: Env) -> ConsoleInputFn {
    let helper = join(&[dirname(bundle_path), "asb-console-input.ps1"]);
    Rc::new(move |record: AgyRecord, text: String| {
        let helper = helper.clone();
        let env = env.clone();
        Box::pin(async move {
            let input = mcode_message_input(&record, &Units::from(text.as_str()));
            tokio::task::spawn_blocking(move || {
                run_console_helper(
                    &input,
                    &helper,
                    |name| find_executable(name, Platform::Windows, &env),
                    run_helper_program,
                    HELPER_TIMEOUT,
                )
            })
            .await
            .unwrap_or_else(|_| {
                Ok(HelperOutcome { ok: false, reason: "helper".into(), typed: true, complete: false, after: None })
            })
        })
    })
}

/// Configuration for `McodeBinding::new`.
pub struct McodeBindConfig {
    pub identity: Option<KeeperIdentity>,
    pub env: Env,
    pub home: String,
    pub kitty_delivery: bool,
    pub pid: u32,
    pub platform: Platform,
    pub records_dir: String,
    pub now: NowFn,
    pub read: ReadRecordsFn,
    pub start_of: StartOfFn,
    pub installed: InstalledFn,
    pub console_input: Option<ConsoleInputFn>,
    pub focus: FocusFn,
    pub exec: ExecFn,
    pub wait: WaitFn,
}

impl McodeBindConfig {
    pub fn new(
        identity: Option<KeeperIdentity>,
        env: Env,
        home: String,
        platform: Platform,
        bundle_path: Option<&str>,
    ) -> Self {
        let records_dir = mcode_records_dir(&env, &home, platform);
        let read_dir = records_dir.clone();
        let read_home = home.clone();
        let console_input =
            if platform.is_windows() { bundle_path.map(|path| default_console_input(path, env.clone())) } else { None };
        Self {
            identity,
            env,
            home,
            kitty_delivery: true,
            pid: std::process::id(),
            platform,
            records_dir,
            now: TerminalHostConfig::default_now(),
            read: Rc::new(move || {
                let read_dir = read_dir.clone();
                let read_home = read_home.clone();
                Box::pin(async move { Ok(read_mcode_records(&read_dir, &read_home)) })
            }),
            start_of: default_start_of(platform),
            installed: Rc::new(|| true),
            console_input,
            focus: TerminalHostConfig::default_focus(),
            exec: TerminalHostConfig::default_exec(),
            wait: TerminalHostConfig::default_wait(),
        }
    }
}

struct BoundMcode {
    id: String,
    instance_id: u64,
    bridge: Bridge,
    host: TerminalHost,
    state_at_ms: Cell<f64>,
}

struct McodeInner {
    identity: Option<KeeperIdentity>,
    env: Env,
    config: String,
    state: String,
    records_dir: String,
    mailbox: Option<String>,
    store_file: String,
    kitty_delivery: bool,
    pid: u32,
    platform: Platform,
    started_at_ms: f64,
    deadline: f64,
    now: NowFn,
    read: ReadRecordsFn,
    start_of: StartOfFn,
    installed: InstalledFn,
    console_input: Option<ConsoleInputFn>,
    focus: FocusFn,
    exec: ExecFn,
    wait: WaitFn,
    resume_id: RefCell<Option<String>>,
    resume_record: RefCell<Option<AgyRecord>>,
    next_instance: Cell<u64>,
    receiver: RefCell<Option<Rc<BoundMcode>>>,
    polling: Rc<SharedPoll>,
    stopped: Cell<bool>,
    saw_record: Cell<bool>,
    wt_for: RefCell<String>,
    receiver_error: RefCell<String>,
}

impl McodeInner {
    async fn live(&self) -> bool {
        let Some(identity) = &self.identity else {
            return false;
        };
        (self.start_of)(identity.agy_pid).await.as_deref() == Some(identity.agy_start_ticks.as_str())
    }

    async fn process_records(&self, identity: &KeeperIdentity) -> io::Result<Vec<AgyRecord>> {
        let records = matching_records((self.read)().await?, identity.agy_pid, &identity.agy_start_ticks);
        if !records.is_empty() {
            self.resume_id.replace(None);
        }
        let id = match self.resume_id.borrow().as_deref() {
            Some(id) if is_mcode_session_id(id) => id.to_owned(),
            _ => return Ok(records),
        };
        // A nested mcode inherits the outer session's environment.
        let target_bridge_id = mcode_bridge_id(&id);
        if peers(&self.config)?.iter().any(|peer| peer.pid != self.pid && peer.session_id == target_bridge_id) {
            self.resume_id.replace(None);
            return Ok(records);
        }
        if self.resume_record.borrow().is_none() {
            let workspace = if self.platform.is_windows() {
                Some(current_dir()?)
            } else {
                uninterrupted(|| fs::read_link(format!("/proc/{}/cwd", identity.agy_pid)))
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            }
            .filter(|w| !w.is_empty());
            let Some(workspace) = workspace else {
                return Ok(records);
            };
            let state_at_ms = if self.platform.is_windows() {
                (js::parse_number(&identity.agy_start_ticks) / 10_000.0).floor() - 11_644_473_600_000.0
            } else {
                self.started_at_ms
            };
            self.resume_record.replace(Some(AgyRecord {
                conversation_id: id,
                workspace,
                state: AgyState::Done,
                state_at_ms,
                created_at_ms: state_at_ms,
                process: Some(ProcessIdentity { pid: identity.agy_pid, start_ticks: identity.agy_start_ticks.clone() }),
                kitty_window_id: identity.kitty_window_id.clone(),
                kitty_pid: identity.kitty_pid.clone(),
                kitty_listen_on: identity.kitty_listen_on.clone(),
                background: false,
                transcript_mtime_path: None,
                event: Some("SessionStart".to_owned()),
                parent_conversation_id: None,
                agent_name: None,
            }));
        }
        Ok(self.resume_record.borrow().clone().into_iter().collect())
    }

    // Keep stateAtMs of the hook: the host compares two reads, and mcode can change the store time of an idle session between them.
    fn settled(&self, record: AgyRecord) -> AgyRecord {
        if matches!(record.state, AgyState::Working | AgyState::Question)
            && ended_in_store(&self.store_file, &record, (self.now)())
        {
            AgyRecord { state: AgyState::Done, event: Some("Stop".to_owned()), ..record }
        } else {
            record
        }
    }

    async fn read_bound(&self, id: &str) -> io::Result<Option<AgyRecord>> {
        let Some(identity) = &self.identity else {
            return Ok(None);
        };
        if !self.live().await || !(self.installed)() {
            return Ok(None);
        }
        let record = self.process_records(identity).await?.into_iter().find(|row| row.conversation_id == id);
        Ok(record.map(|r| self.settled(r)))
    }

    async fn release(&self) -> io::Result<()> {
        let Some(old) = self.receiver.borrow_mut().take() else {
            return Ok(());
        };
        let update_res: io::Result<()> = async {
            old.host.close().await?;
            if let Some(fut) = old.bridge.update_runtime(&agy_runtime(None), false)? {
                fut.await;
            }
            Ok(())
        }
        .await;
        let close_res = old.bridge.close().await;
        close_res.and(update_res)
    }

    async fn poll(self: &Rc<Self>) -> io::Result<bool> {
        if self.stopped.get() {
            return Ok(false);
        }
        let Some(identity) = &self.identity else {
            return Ok(true);
        };
        if !self.live().await || !(self.installed)() {
            self.receiver_error.replace(MCODE_RECEIVER_ERROR.to_owned());
            self.release().await?;
            return Ok(false);
        }
        let records = self.process_records(identity).await?;
        let bound = self.receiver.borrow().clone();
        let record = select_bound_record(&records, bound.as_ref().map(|b| (b.id.as_str(), b.state_at_ms.get())));
        let Some(record) = record else {
            if !self.saw_record.get() && (self.now)() >= self.deadline {
                self.receiver_error.replace(MCODE_NO_RECORD.to_owned());
            }
            let bound_now = self.receiver.borrow().clone();
            if let Some(b) = bound_now {
                b.host.poll(None).await?;
                if let Some(fut) = b.bridge.update_runtime(&agy_runtime(None), false)? {
                    fut.await;
                }
            }
            return Ok(true);
        };
        self.saw_record.set(true);
        let id = record.conversation_id.clone();
        // Written once per session, also when no receiver starts: the engine focus needs only this file.
        if *self.wt_for.borrow() != id {
            self.wt_for.replace(id.clone());
            write_wt(&self.records_dir, &id, identity, &self.env);
        }
        let needs_release = self.receiver.borrow().as_ref().is_some_and(|b| b.id != id);
        if needs_release {
            self.release().await?;
        }
        if self.receiver.borrow().is_none() {
            let bridge_id = mcode_bridge_id(&id);
            if peers(&self.config)?.iter().any(|peer| peer.pid != self.pid && peer.session_id == bridge_id) {
                return Ok(true);
            }
            let weak = Rc::downgrade(self);
            let read_id = id.clone();
            let host = TerminalHost::new(TerminalHostConfig {
                id: id.clone(),
                pid: self.pid,
                state_dir: Some(self.state.clone()),
                mailbox: self.mailbox.clone(),
                read: Rc::new(move || {
                    let weak = weak.clone();
                    let read_id = read_id.clone();
                    Box::pin(async move {
                        match weak.upgrade() {
                            Some(inner) => inner.read_bound(&read_id).await,
                            None => Ok(None),
                        }
                    })
                }),
                kitty_delivery: self.kitty_delivery,
                focus: Rc::clone(&self.focus),
                exec: Rc::clone(&self.exec),
                wait: Rc::clone(&self.wait),
                now: Rc::clone(&self.now),
                provider: Provider::Mcode,
                console_input: self.console_input.clone(),
            });
            let mut bridge_opt: Option<Bridge> = None;
            let start_res: io::Result<()> = async {
                let bridge = Bridge::with_env(
                    &bridge_id,
                    &self.config,
                    &self.state,
                    "",
                    Rc::new(host.clone()) as Rc<dyn Host>,
                    self.env.clone(),
                )?;
                bridge_opt = Some(bridge.clone());
                let sock_dir = if self.platform.is_windows() {
                    String::new()
                } else {
                    socket_directory(&self.env, self.platform)?
                };
                bridge.start(&sock_dir, &record.workspace, None).await
            }
            .await;
            if start_res.is_err() {
                if let Some(bridge) = bridge_opt {
                    let _ = bridge.close().await;
                }
                self.receiver_error.replace(host.receiver_error().to_owned());
                return Ok(true);
            }
            let bridge = bridge_opt.expect("bridge initialized on Ok");
            let instance_id = self.next_instance.get().wrapping_add(1);
            self.next_instance.set(instance_id);
            self.receiver.replace(Some(Rc::new(BoundMcode {
                id: id.clone(),
                instance_id,
                bridge,
                host,
                state_at_ms: Cell::new(record.state_at_ms),
            })));
            let other_receivers: HashSet<String> = peers(&self.config)?
                .into_iter()
                .filter(|peer| peer.pid != self.pid)
                .map(|peer| peer.session_id)
                .collect();
            for own in &records {
                if !other_receivers.contains(&mcode_bridge_id(&own.conversation_id)) {
                    clean_agy_mailbox(self.mailbox.as_deref(), &own.conversation_id);
                }
            }
        }
        let bound_now = self.receiver.borrow().clone();
        if let Some(b) = bound_now {
            b.state_at_ms.set(b.state_at_ms.get().max(record.state_at_ms));
            let current = self.settled(record);
            let rt = agy_runtime(Some(&current));
            b.host.poll(Some(current)).await?;
            if let Some(fut) = b.bridge.update_runtime(&rt, false)? {
                fut.await;
            }
        }
        Ok(true)
    }
}

/// Live binding between a MiniMax Code parent process and its active Bridge receiver.
#[derive(Clone)]
pub struct McodeBinding(Rc<McodeInner>);

impl McodeBinding {
    pub fn new(config: McodeBindConfig) -> io::Result<Self> {
        let config_dir = config_directory(&config.env, &config.home);
        let state = mcode_state(&config.env, &config.home, config.platform);
        let mailbox = if config.platform.is_windows() { None } else { mcode_mailbox_dir(&config.env) };
        let store_file = mcode_store_file(&mcode_data_dir(&config.env, &config.home)?);
        let started_at_ms = (config.now)();
        let deadline = started_at_ms + 30_000.0;
        let resume_id = config.env.get("ASB_MCODE_SESSION").cloned();
        let receiver_error = if config.identity.is_some() {
            "Waiting for the mcode SessionStart hook record."
        } else {
            "ASB could not find the mcode parent process."
        };
        Ok(Self(Rc::new(McodeInner {
            identity: config.identity,
            env: config.env,
            config: config_dir,
            state,
            records_dir: config.records_dir,
            mailbox,
            store_file,
            kitty_delivery: config.kitty_delivery,
            pid: config.pid,
            platform: config.platform,
            started_at_ms,
            deadline,
            now: config.now,
            read: config.read,
            start_of: config.start_of,
            installed: config.installed,
            console_input: config.console_input,
            focus: config.focus,
            exec: config.exec,
            wait: config.wait,
            resume_id: RefCell::new(resume_id),
            resume_record: RefCell::new(None),
            next_instance: Cell::new(0),
            receiver: RefCell::new(None),
            polling: Rc::new(SharedPoll::new()),
            stopped: Cell::new(false),
            saw_record: Cell::new(false),
            wt_for: RefCell::new(String::new()),
            receiver_error: RefCell::new(receiver_error.to_owned()),
        })))
    }

    pub async fn live(&self) -> bool {
        self.0.live().await
    }

    /// Runs one poll, sharing an already in-flight poll across concurrent callers.
    pub async fn tick(&self) -> io::Result<bool> {
        self.0
            .polling
            .tick(|| {
                let inner = Rc::clone(&self.0);
                Box::pin(async move { inner.poll().await })
            })
            .await
    }

    pub fn current(&self, _meta: Option<&Lossless>) -> io::Result<BoundBridge> {
        let guard = self.0.receiver.borrow();
        let Some(bound) = guard.as_ref() else {
            return Err(io::Error::other(self.0.receiver_error.borrow().clone()));
        };
        if self.0.stopped.get() {
            return Err(io::Error::other(self.0.receiver_error.borrow().clone()));
        }
        Ok(BoundBridge { instance_id: bound.instance_id, bridge: bound.bridge.clone() })
    }

    pub async fn close(&self) -> io::Result<()> {
        self.0.stopped.set(true);
        self.0.polling.wait().await;
        self.0.release().await
    }
}

/// Runs an mcode MCP server over `(reader, writer)` with optional keeper handover and shutdown handover.
#[allow(clippy::too_many_arguments)]
pub async fn run_mcode_server_io<R, W>(
    binding: McodeBinding,
    file: Option<KeeperFile>,
    bundle_path: String,
    env: Env,
    installed: InstalledFn,
    reader: R,
    writer: W,
    poll_interval: Duration,
    handle_signals: bool,
) -> io::Result<()>
where
    R: AsyncRead + Unpin + 'static,
    W: AsyncWrite + Unpin + 'static,
{
    let handover_file = file.clone();
    let spec = TerminalServerSpec {
        current_bound: Rc::new({
            let b = binding.clone();
            move |meta| b.current(meta)
        }),
        tick: Rc::new({
            let b = binding.clone();
            move || {
                let b = b.clone();
                Box::pin(async move { b.tick().await })
            }
        }),
        cleanup: Rc::new({
            let b = binding;
            let env = env.clone();
            move |disconnected: bool| {
                let b = b.clone();
                let f = file.clone();
                let env = env.clone();
                let bundle_path = bundle_path.clone();
                let installed = Rc::clone(&installed);
                Box::pin(async move {
                    let step: io::Result<()> = async {
                        if b.close().await.is_err() {
                            log_error("mcode Bridge cleanup failed.");
                        }
                        if disconnected
                            && let Some(f) = &f
                            && b.live().await
                            && installed()
                        {
                            f.start(&bundle_path, &env).await?;
                        }
                        Ok(())
                    }
                    .await;
                    if step.is_err() {
                        log_error("mcode keeper handover failed.");
                    }
                })
            }
        }),
        before_poll: handover_file.map(|f| {
            Box::new(move || -> crate::host::LocalFuture<'static, io::Result<()>> {
                Box::pin(async move { f.handover(None).await })
            }) as crate::terminal_host::tools::BeforePollFn
        }),
        install_signals: Box::new(move |disconnect| install_mcode_signals(handle_signals, disconnect)),
        env,
        texts: MCODE_TOOL_TEXTS,
        poll_failed_msg: "mcode Bridge poll failed.",
        poll_interval,
        wait_calls_on_close: false,
    };
    run_terminal_server_io(spec, reader, writer).await
}

/// Runs a detached mcode keeper process (`--keep <identity>`).
pub async fn run_mcode_keeper(
    binding: McodeBinding,
    file: KeeperFile,
    owner: KeeperOwner,
    poll_interval: Duration,
    handle_signals: bool,
) {
    let closing = Rc::new(Cell::new(false));
    let timer_handle: Rc<RefCell<Option<AbortHandle>>> = Rc::new(RefCell::new(None));
    let done = Rc::new(Notify::new());

    let shutdown: Rc<dyn Fn()> = Rc::new({
        let closing = Rc::clone(&closing);
        let timer_handle = Rc::clone(&timer_handle);
        let done = Rc::clone(&done);
        let binding = binding.clone();
        let file = file.clone();
        let owner = owner.clone();
        move || {
            if closing.replace(true) {
                return;
            }
            if let Some(h) = timer_handle.borrow_mut().take() {
                h.abort();
            }
            let b = binding.clone();
            let f = file.clone();
            let o = owner.clone();
            let done = Rc::clone(&done);
            spawn_local(async move {
                if b.close().await.is_err() {
                    log_error("mcode Bridge cleanup failed.");
                }
                if f.remove(&o).is_err() {
                    log_error("mcode keeper handover failed.");
                }
                done.notify_waiters();
            });
        }
    });

    let signal_handles = install_mcode_signals(handle_signals, Rc::clone(&shutdown));

    if !closing.get() {
        let b = binding.clone();
        let f = file.clone();
        let o = owner.clone();
        let sd = Rc::clone(&shutdown);
        let cl = Rc::clone(&closing);
        let handle = spawn_local(async move {
            let mut ticker = interval(poll_interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                if cl.get() {
                    break;
                }
                if !f.matches(&o) {
                    sd();
                    break;
                }
                let b_tick = b.clone();
                let sd_tick = Rc::clone(&sd);
                spawn_local(async move {
                    match b_tick.tick().await {
                        Ok(true) => {}
                        Ok(false) => sd_tick(),
                        Err(_) => log_error("mcode Bridge poll failed."),
                    }
                });
            }
        })
        .abort_handle();
        timer_handle.replace(Some(handle));
    }

    done.notified().await;
    for h in signal_handles {
        h.abort();
    }
}

/// Registers persistent (`on`, not `once`) SIGINT/SIGTERM handlers that ignore repeated signals during shutdown.
fn install_mcode_signals(handle_signals: bool, disconnect: Rc<dyn Fn()>) -> Vec<AbortHandle> {
    let mut handles = Vec::new();
    if !handle_signals {
        return handles;
    }
    #[cfg(unix)]
    {
        for kind in [tokio::signal::unix::SignalKind::interrupt(), tokio::signal::unix::SignalKind::terminate()] {
            if let Ok(mut sig) = tokio::signal::unix::signal(kind) {
                let d = Rc::clone(&disconnect);
                let handle = spawn_local(async move {
                    while sig.recv().await.is_some() {
                        d();
                    }
                })
                .abort_handle();
                handles.push(handle);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let d = Rc::clone(&disconnect);
        let handle = spawn_local(async move {
            while tokio::signal::ctrl_c().await.is_ok() {
                d();
            }
        })
        .abort_handle();
        handles.push(handle);
    }
    handles
}

/// Formats an uncaught mcode CLI error with Bun's `error: ` prefix for plain errors and no prefix for system errors.
fn format_mcode_cli_error(err: &io::Error) -> String {
    let msg = err.to_string();
    if !asb_core::process::error_code(err).is_empty()
        || msg.split_once(": ").is_some_and(|(code, _)| {
            code.starts_with('E')
                && code.len() >= 2
                && code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
    {
        msg
    } else {
        format!("error: {msg}")
    }
}

/// Production CLI entrypoint for an mcode Bridge process (`bundle_path` plus optional `["--keep", identity_json, pid_of_the_starter]`).
pub async fn run_mcode_cli(bundle_path: &str, args: &[String]) -> i32 {
    let env = current_env();
    let platform = Platform::CURRENT;
    let home = match home_dir() {
        Ok(h) => h,
        Err(err) => {
            log_error(&format_mcode_cli_error(&err));
            return 1;
        }
    };
    let keeping = args.first().map(String::as_str) == Some("--keep");
    let identity: Option<KeeperIdentity> = if keeping {
        let raw = args.get(1).map(String::as_str).unwrap_or("undefined");
        let json = match parse_json(raw) {
            Ok(j) => j,
            Err(err) => {
                log_error(&format!("SyntaxError: {err}"));
                return 1;
            }
        };
        match parse_keeper_parent(Some(&json)) {
            Ok(id) => Some(id),
            Err(err) => {
                log_error(&format!("Invalid keeper parent: {err}"));
                return 1;
            }
        }
    } else if platform.is_windows() {
        let pid = std::process::id();
        tokio::task::spawn_blocking(move || mcode_windows_process(pid, &run_command))
            .await
            .ok()
            .flatten()
            .map(KeeperIdentity::from)
    } else {
        mcode_process(std::process::id(), read_proc).map(KeeperIdentity::from)
    };

    let bundle_owned = bundle_path.to_owned();
    let installed: InstalledFn = Rc::new(move || Path::new(&bundle_owned).exists());
    let file = match identity
        .as_ref()
        .map(|id| KeeperFile::new(&mcode_state(&env, &home, platform), id.clone(), platform, None))
        .transpose()
    {
        Ok(f) => f,
        Err(err) => {
            log_error(&format_mcode_cli_error(&err));
            return 1;
        }
    };

    let mut cfg = McodeBindConfig::new(identity, env.clone(), home, platform, Some(bundle_path));
    cfg.installed = Rc::clone(&installed);
    let binding = match McodeBinding::new(cfg) {
        Ok(b) => b,
        Err(err) => {
            log_error(&format_mcode_cli_error(&err));
            return 1;
        }
    };

    if keeping {
        let Some(file) = file else {
            return 0;
        };
        let owner = file.published().await;
        // On Windows, `bridge/dist/mcode.js` cannot become this program. Then the published process is its Bun, and this argument has the process ID.
        let started_pid = args.get(2).and_then(|pid| pid.parse().ok()).unwrap_or_else(std::process::id);
        let start = default_start_of(platform)(started_pid).await;
        let Some(owner) = owner.filter(|o| o.pid == started_pid && start.as_deref() == Some(o.start_ticks.as_str()))
        else {
            return 0;
        };
        run_mcode_keeper(binding, file, owner, Duration::from_millis(1000), true).await;
        exit(0);
    }

    match run_mcode_server_io(
        binding,
        file,
        bundle_path.to_owned(),
        env,
        installed,
        StdinReader::spawn(),
        StdoutWriter,
        Duration::from_millis(1000),
        true,
    )
    .await
    {
        Ok(()) => exit(0),
        Err(err) => {
            log_error(&format_mcode_cli_error(&err));
            1
        }
    }
}
