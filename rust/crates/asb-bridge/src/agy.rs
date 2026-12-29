//! Antigravity CLI (agy) binding and MCP server over stdio.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use asb_core::agy::mailbox::agy_mailbox_dir;
use asb_core::agy::records::{AgyRecord, read_agy_records};
use asb_core::focus::{ProcessIdentity, agy_process, read_proc};
use asb_core::js::Lossless;
use asb_core::path::join;
use asb_core::platform::{Env, Platform, current_env, home_dir};
use asb_core::platform_paths::records_dir;
use asb_core::program::log_error;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::bridge::Bridge;
use crate::codex_hook::install_once_signals;
use crate::host::{Host, LocalFuture};
use crate::keeper::{StartOfFn, default_start_of};
use crate::mcp::{StdinReader, StdoutWriter};
use crate::peer::peers;
use crate::terminal_host::host::{
    AGY_RECEIVER_ERROR, ExecFn, FocusFn, NowFn, TerminalHost, TerminalHostConfig, WaitFn, agy_runtime,
    clean_agy_mailbox,
};
use crate::terminal_host::screen::Provider;
use crate::terminal_host::tools::{
    BoundBridge, SharedPoll, TerminalServerSpec, TerminalToolTexts, config_directory, matching_records,
    run_terminal_server_io, select_bound_record, socket_directory,
};

pub const AGY_KITTY_DELIVERY: bool = true;
pub const AGY_NO_RECORD: &str =
    "ASB has no agy hook record for this process. The ASB agy hook writes its first record on the first turn.";
pub const AGY_META_KEY: &str = "antigravity.google/root_conversation_id";

const AGY_TOOL_TEXTS: TerminalToolTexts = TerminalToolTexts {
    changed_nothing_sent: "The agy conversation changed. Nothing sent.",
    no_elicitation: "This agy client cannot show an ASB inbox policy dialog.",
    changed_no_policy: "The agy conversation changed. No policy changed.",
};

pub type ReadRecordsFn = Rc<dyn Fn() -> LocalFuture<'static, io::Result<Vec<AgyRecord>>>>;
pub type InstalledFn = Rc<dyn Fn() -> bool>;

/// Verifies `_meta["antigravity.google/root_conversation_id"]` matches the bound conversation ID (case-insensitive).
pub fn check_agy_caller(meta: Option<&Lossless>, id: &str) -> io::Result<()> {
    let caller = meta.and_then(|m| m.get(AGY_META_KEY));
    match caller {
        Some(Lossless::String(units)) if units.to_lower_case().to_string_lossy() == id => Ok(()),
        _ => Err(io::Error::other("The agy MCP caller does not match the bound conversation. Nothing sent.")),
    }
}

/// Configuration for `AgyBinding::new`.
pub struct AgyBindConfig {
    pub identity: Option<ProcessIdentity>,
    pub env: Env,
    pub home: String,
    pub kitty_delivery: bool,
    pub pid: u32,
    pub platform: Platform,
    pub now: NowFn,
    pub read: ReadRecordsFn,
    pub start_of: StartOfFn,
    pub installed: InstalledFn,
    pub focus: FocusFn,
    pub exec: ExecFn,
    pub wait: WaitFn,
}

impl AgyBindConfig {
    pub fn new(identity: Option<ProcessIdentity>, env: Env, home: String, platform: Platform) -> Self {
        let dir = records_dir("agy", &env, &home, platform);
        let read_home = home.clone();
        Self {
            identity,
            env,
            home,
            kitty_delivery: AGY_KITTY_DELIVERY,
            pid: std::process::id(),
            platform,
            now: TerminalHostConfig::default_now(),
            read: Rc::new(move || {
                let dir = dir.clone();
                let read_home = read_home.clone();
                Box::pin(async move { Ok(read_agy_records(&dir, &read_home)) })
            }),
            start_of: default_start_of(platform),
            installed: Rc::new(|| true),
            focus: TerminalHostConfig::default_focus(),
            exec: TerminalHostConfig::default_exec(),
            wait: TerminalHostConfig::default_wait(),
        }
    }
}

struct BoundAgy {
    instance_id: u64,
    bridge: Bridge,
    host: TerminalHost,
    state_at_ms: Cell<f64>,
}

struct AgyInner {
    identity: Option<ProcessIdentity>,
    env: Env,
    config: String,
    state: String,
    mailbox: Option<String>,
    kitty_delivery: bool,
    pid: u32,
    platform: Platform,
    deadline: f64,
    now: NowFn,
    read: ReadRecordsFn,
    start_of: StartOfFn,
    installed: InstalledFn,
    focus: FocusFn,
    exec: ExecFn,
    wait: WaitFn,
    next_instance: Cell<u64>,
    receiver: RefCell<Option<Rc<BoundAgy>>>,
    polling: Rc<SharedPoll>,
    stopped: Cell<bool>,
    saw_record: Cell<bool>,
    receiver_error: RefCell<String>,
}

impl AgyInner {
    async fn live(&self) -> bool {
        let Some(identity) = &self.identity else {
            return false;
        };
        (self.start_of)(identity.pid).await.as_deref() == Some(identity.start_ticks.as_str())
    }

    async fn read_bound(&self, id: &str) -> io::Result<Option<AgyRecord>> {
        let Some(identity) = &self.identity else {
            return Ok(None);
        };
        if !self.live().await || !(self.installed)() {
            return Ok(None);
        }
        let records = (self.read)().await?;
        Ok(matching_records(records, identity.pid, &identity.start_ticks)
            .into_iter()
            .find(|row| row.conversation_id == id))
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
            self.receiver_error.replace(AGY_RECEIVER_ERROR.to_owned());
            self.release().await?;
            return Ok(false);
        }
        let records = matching_records((self.read)().await?, identity.pid, &identity.start_ticks);
        let bound = self.receiver.borrow().clone();
        let record = select_bound_record(&records, bound.as_ref().map(|b| (b.bridge.thread_id(), b.state_at_ms.get())));
        let Some(record) = record else {
            if !self.saw_record.get() && (self.now)() >= self.deadline {
                self.receiver_error.replace(AGY_NO_RECORD.to_owned());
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
        let needs_release = self.receiver.borrow().as_ref().is_some_and(|b| b.bridge.thread_id() != id);
        if needs_release {
            self.release().await?;
        }
        if self.receiver.borrow().is_none() {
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
                provider: Provider::Agy,
                console_input: None,
            });
            let mut bridge_opt: Option<Bridge> = None;
            let start_res: io::Result<()> = async {
                let bridge = Bridge::with_env(
                    &id,
                    &self.config,
                    &self.state,
                    "",
                    Rc::new(host.clone()) as Rc<dyn Host>,
                    self.env.clone(),
                )?;
                bridge_opt = Some(bridge.clone());
                let sock_dir = socket_directory(&self.env, self.platform)?;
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
            self.receiver.replace(Some(Rc::new(BoundAgy {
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
                if !other_receivers.contains(&own.conversation_id) {
                    clean_agy_mailbox(self.mailbox.as_deref(), &own.conversation_id);
                }
            }
        }
        let bound_now = self.receiver.borrow().clone();
        if let Some(b) = bound_now {
            b.state_at_ms.set(b.state_at_ms.get().max(record.state_at_ms));
            let rt = agy_runtime(Some(&record));
            b.host.poll(Some(record)).await?;
            if let Some(fut) = b.bridge.update_runtime(&rt, false)? {
                fut.await;
            }
        }
        Ok(true)
    }
}

/// Live binding between an agy parent process and its active Bridge receiver.
#[derive(Clone)]
pub struct AgyBinding(Rc<AgyInner>);

impl AgyBinding {
    pub fn new(config: AgyBindConfig) -> Self {
        let config_dir = config_directory(&config.env, &config.home);
        let state = join(&[&config.home, ".local", "state", "asb-bridge", "agy"]);
        let mailbox = agy_mailbox_dir(&config.env);
        let deadline = (config.now)() + 30_000.0;
        let receiver_error = if config.identity.is_some() {
            "Waiting for the agy SessionStart hook record."
        } else {
            "ASB could not find the agy parent process."
        };
        Self(Rc::new(AgyInner {
            identity: config.identity,
            env: config.env,
            config: config_dir,
            state,
            mailbox,
            kitty_delivery: config.kitty_delivery,
            pid: config.pid,
            platform: config.platform,
            deadline,
            now: config.now,
            read: config.read,
            start_of: config.start_of,
            installed: config.installed,
            focus: config.focus,
            exec: config.exec,
            wait: config.wait,
            next_instance: Cell::new(0),
            receiver: RefCell::new(None),
            polling: Rc::new(SharedPoll::new()),
            stopped: Cell::new(false),
            saw_record: Cell::new(false),
            receiver_error: RefCell::new(receiver_error.to_owned()),
        }))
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

    /// Returns the currently bound `Bridge` after verifying the agy caller `_meta`.
    pub fn current(&self, meta: Option<&Lossless>) -> io::Result<BoundBridge> {
        let guard = self.0.receiver.borrow();
        let Some(bound) = guard.as_ref() else {
            return Err(io::Error::other(self.0.receiver_error.borrow().clone()));
        };
        if self.0.stopped.get() {
            return Err(io::Error::other(self.0.receiver_error.borrow().clone()));
        }
        check_agy_caller(meta, bound.bridge.thread_id())?;
        Ok(BoundBridge { instance_id: bound.instance_id, bridge: bound.bridge.clone() })
    }

    /// Stops future polls, waits for any in-flight poll, and releases the active receiver.
    pub async fn close(&self) -> io::Result<()> {
        self.0.stopped.set(true);
        self.0.polling.wait().await;
        self.0.release().await
    }
}

/// Runs the agy MCP server over an arbitrary async `(reader, writer)` pair.
pub async fn run_agy_server_io<R, W>(
    binding: AgyBinding,
    env: Env,
    reader: R,
    writer: W,
    poll_interval: Duration,
    handle_signals: bool,
) -> io::Result<()>
where
    R: AsyncRead + Unpin + 'static,
    W: AsyncWrite + Unpin + 'static,
{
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
            move |_disconnected| {
                let b = b.clone();
                Box::pin(async move {
                    if b.close().await.is_err() {
                        log_error("agy Bridge cleanup failed.");
                    }
                })
            }
        }),
        before_poll: None,
        install_signals: Box::new(move |disconnect| install_once_signals(handle_signals, disconnect)),
        env,
        texts: AGY_TOOL_TEXTS,
        poll_failed_msg: "agy Bridge poll failed.",
        poll_interval,
        wait_calls_on_close: true,
    };
    run_terminal_server_io(spec, reader, writer).await
}

/// Production CLI entrypoint for an agy Bridge process started with `bundle_path` (`agy.js`).
pub async fn run_agy_cli(bundle_path: &str) -> i32 {
    let env = current_env();
    let platform = Platform::CURRENT;
    let home = match home_dir() {
        Ok(h) => h,
        Err(err) => {
            log_error(&err.to_string());
            return 1;
        }
    };
    let identity = if platform.is_windows() { None } else { agy_process(std::process::id(), read_proc) };
    let mut cfg = AgyBindConfig::new(identity, env.clone(), home, platform);
    let bundle = bundle_path.to_owned();
    cfg.installed = Rc::new(move || Path::new(&bundle).exists());
    let binding = AgyBinding::new(cfg);
    match run_agy_server_io(binding, env, StdinReader::spawn(), StdoutWriter, Duration::from_millis(1000), true).await {
        Ok(()) => 0,
        Err(err) => {
            log_error(&err.to_string());
            1
        }
    }
}
