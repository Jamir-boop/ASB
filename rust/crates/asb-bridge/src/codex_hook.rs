//! Codex SessionStart/SessionEnd hook, detached receiver daemon (`--receive`), and post-restart revival (`--revive`).
//! Port of `bridge/src/hook.ts`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
#[cfg(unix)]
use std::fs;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::process::Stdio;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::path::{dirname, is_absolute, join};
use asb_core::platform::{Env, Platform, current_env, home_dir};
use asb_core::process::{error_code, start_with};
use asb_core::program::{exit, log_error};
use asb_core::resume::detach;
use asb_core::runtime_text::{bun, remove_file};
use indexmap::IndexMap;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep, timeout};

use crate::app_server::loaded_app_server_threads;
use crate::bridge::Bridge;
use crate::codex::{app_server_socket, discover_target, read_codex_cwd, watch_codex};
use crate::host::codex_ipc_path;
use crate::peer::{native_peer, peer_address, peers, remove_receiver_files, remove_stale_receivers};
use crate::platform::{check_pid_i64, parse_json, private_directory, process_start, process_start_i64, user_id};
use crate::zod::{self, Field, Schema, TextRule, text_of};

/// Subcommand name for the Codex MCP server (`asb codex-mcp`).
pub const CODEX_MCP_COMMAND: &str = "codex-mcp";
/// Subcommand name for the Codex hook (`asb codex-hook`).
pub const CODEX_HOOK_COMMAND: &str = "codex-hook";
/// Flag passed to `asb codex-hook` for the detached receiver process.
pub const CODEX_HOOK_RECEIVE_FLAG: &str = "--receive";
/// Flag passed to `asb codex-hook` for the revival sweep.
pub const CODEX_HOOK_REVIVE_FLAG: &str = "--revive";

/// An ended task that Codex has not loaded and that has no receiver loses its state file after 30 days.
pub const STATE_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Default desktop probe deadline during revival (1 s).
pub const DEFAULT_REVIVE_PROBE_TIMEOUT_MS: u64 = 1_000;

/// Validated hook event JSON read from stdin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookEvent {
    pub session_id: String,
    pub cwd: String,
    pub hook_event_name: String,
    pub generation: Option<String>,
}

fn event_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![
            ("session_id", Field::Needed(zod::uuid())),
            ("cwd", Field::Needed(Schema::Text(vec![TextRule::Refine(is_absolute)]))),
            ("hook_event_name", Field::Needed(zod::one_of(&["SessionStart", "SessionEnd"]))),
            ("generation", Field::Optional(zod::uuid())),
        ])
    });
    &SCHEMA
}

fn readiness_schema() -> &'static Schema {
    static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![("ready", Field::Optional(Schema::Bool)), ("error", Field::Optional(zod::text()))])
    });
    &SCHEMA
}

/// Parses and validates a Codex hook event JSON string.
pub fn parse_hook_event(raw: &str) -> io::Result<HookEvent> {
    let json = parse_json(raw)?;
    let parsed = event_schema().parse(Some(&json)).map_err(io::Error::from)?;
    Ok(HookEvent {
        session_id: text_of(&parsed, "session_id").unwrap_or_default(),
        cwd: text_of(&parsed, "cwd").unwrap_or_default(),
        hook_event_name: text_of(&parsed, "hook_event_name").unwrap_or_default(),
        generation: text_of(&parsed, "generation"),
    })
}

/// Resolved directories and paths for one hook invocation.
#[derive(Clone, Debug)]
pub struct HookPaths {
    pub config_dir: String,
    pub codex_home: String,
    pub state_dir: String,
    pub ipc_path: String,
}

impl HookPaths {
    /// Resolves paths from `env`, keeping explicitly set empty env vars as empty strings and
    /// querying the home directory only when `CLAUDE_CONFIG_DIR` or `CODEX_HOME` is absent.
    pub fn from_env(env: &Env, platform: Platform) -> io::Result<Self> {
        let mut cached_home: Option<String> = None;
        let mut resolve_home = || -> io::Result<String> {
            if let Some(h) = &cached_home {
                return Ok(h.clone());
            }
            let home = env
                .get(if platform.is_windows() { "USERPROFILE" } else { "HOME" })
                .filter(|v| !v.is_empty())
                .cloned()
                .map(Ok)
                .unwrap_or_else(home_dir)?;
            cached_home = Some(home.clone());
            Ok(home)
        };
        let config_dir = match env.get("CLAUDE_CONFIG_DIR") {
            Some(v) => v.clone(),
            None => join(&[&resolve_home()?, ".claude"]),
        };
        let codex_home = match env.get("CODEX_HOME") {
            Some(v) => v.clone(),
            None => join(&[&resolve_home()?, ".codex"]),
        };
        let state_dir = join(&[&codex_home, "plugin-state", "asb-bridge"]);
        let ipc_path = codex_ipc_path(&codex_home, platform);
        Ok(Self { config_dir, codex_home, state_dir, ipc_path })
    }
}

fn receiver(config_dir: &str, thread_id: &str) -> io::Result<Option<crate::peer::Peer>> {
    let matches: Vec<_> = peers(config_dir)?
        .into_iter()
        .filter(|peer| peer.session_id == thread_id && peer.entrypoint.as_deref() == Some("codex-asb-bridge"))
        .collect();
    if matches.len() > 1 {
        return Err(io::Error::other("Multiple receivers claim this Codex task"));
    }
    Ok(matches.into_iter().next())
}

async fn live(config_dir: &str, thread_id: &str) -> bool {
    let step: io::Result<bool> = async {
        remove_stale_receivers(config_dir, thread_id, "codex-asb-bridge").await?;
        let Some(active) = receiver(config_dir, thread_id)? else {
            return Ok(false);
        };
        let Some(recorded) = active.proc_start.as_deref() else {
            return Ok(false);
        };
        Ok(process_start(active.pid).await? == recorded)
    }
    .await;
    step.unwrap_or(false)
}

/// Chooses the private Unix socket directory for a new Codex receiver, falling back to `/tmp/cc-socks-<uid>`.
pub fn socket_directory(config_dir: &str, env: &Env, platform: Platform) -> io::Result<String> {
    let rows = peers(config_dir)?;
    let preferred = if let Some(live_peer) = native_peer(&rows) {
        dirname(&live_peer.messaging_socket_path).to_owned()
    } else {
        // JS `??` semantics: an empty XDG_RUNTIME_DIR stays empty and yields a relative `cc-socks` path.
        let base = env.get("XDG_RUNTIME_DIR").or_else(|| env.get("CLAUDE_CODE_TMPDIR")).map_or("/tmp", String::as_str);
        join(&[base, "cc-socks"])
    };
    let attempt: io::Result<String> = (|| {
        let probe = join(&[&preferred, &format!("{}.sock", std::process::id())]);
        if probe.len() > 103 {
            return Err(io::Error::other("Socket path too long"));
        }
        bun::create_private_dir(&preferred)?;
        private_directory(&preferred, platform)?;
        Ok(preferred)
    })();
    match attempt {
        Ok(dir) => Ok(dir),
        Err(_) => {
            let fallback = format!("/tmp/cc-socks-{}", user_id());
            bun::create_private_dir(&fallback)?;
            private_directory(&fallback, platform)?;
            Ok(fallback)
        }
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn restore_default_signal(sig: libc::c_int) {
    // No used crate exposes a safe form of resetting a signal disposition to SIG_DFL.
    // Restores the default disposition immediately after the first signal so a second signal
    // terminates the process even if graceful close blocks in SQLite or I/O.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn terminate_with_signal(sig: libc::c_int) -> ! {
    // Re-raises the signal under its default disposition if a second signal arrived before SIG_DFL was restored.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
    exit(128 + sig)
}

/// Registers `once`-semantics SIGINT and SIGTERM handlers shared by the Codex hook, agy, and Pi sidecar:
/// the first signal restores the default disposition and calls `shutdown`, and a second equal signal ends the process.
pub(crate) fn install_once_signals(handle_signals: bool, shutdown: Rc<dyn Fn()>) -> Vec<tokio::task::AbortHandle> {
    let mut handles = Vec::new();
    if !handle_signals {
        return handles;
    }
    #[cfg(unix)]
    {
        for (kind, raw_sig) in [
            (tokio::signal::unix::SignalKind::interrupt(), libc::SIGINT),
            (tokio::signal::unix::SignalKind::terminate(), libc::SIGTERM),
        ] {
            if let Ok(mut sig) = tokio::signal::unix::signal(kind) {
                let sd = Rc::clone(&shutdown);
                let handle = spawn_local(async move {
                    if sig.recv().await.is_some() {
                        // `once`: restore default disposition before shutdown so a second equal signal ends the process.
                        restore_default_signal(raw_sig);
                        sd();
                        if sig.recv().await.is_some() {
                            terminate_with_signal(raw_sig);
                        }
                    }
                })
                .abort_handle();
                handles.push(handle);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let sd = Rc::clone(&shutdown);
        let handle = spawn_local(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                sd();
            }
        })
        .abort_handle();
        handles.push(handle);
    }
    handles
}

#[cfg(unix)]
pub(crate) fn kill_pid_term(pid: u32) -> io::Result<()> {
    let Ok(raw) = i32::try_from(pid) else {
        return Err(io::Error::other(bun::kill_message("ERR_INVALID_ARG_TYPE")));
    };
    let Some(pid_val) = rustix::process::Pid::from_raw(raw) else {
        return Err(io::Error::other(bun::kill_message("ESRCH")));
    };
    rustix::process::kill_process(pid_val, rustix::process::Signal::TERM)
        .map_err(|err| io::Error::other(bun::kill_message(&error_code(&err.into()))))
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn kill_pid_term(pid: u32) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    // std has no call to terminate a process by PID; handle is checked, used once, and closed.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            let err = io::Error::last_os_error();
            let code = if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                "ESRCH".into()
            } else {
                error_code(&err)
            };
            return Err(io::Error::other(bun::kill_message(&code)));
        }
        let ok = TerminateProcess(handle, 1);
        let err = io::Error::last_os_error();
        CloseHandle(handle);
        if ok == 0 {
            return Err(io::Error::other(bun::kill_message(&error_code(&err))));
        }
    }
    Ok(())
}

/// Closes stdout (and on Unix also redirects stdin/stdout to `/dev/null`) so the receiver holds no hook pipe.
fn detach_receiver_stdio(close_stdin: bool) {
    #[cfg(unix)]
    {
        if let Ok(devnull) = fs::OpenOptions::new().read(true).write(true).open("/dev/null") {
            let _ = rustix::stdio::dup2_stdout(&devnull);
            if close_stdin {
                let _ = rustix::stdio::dup2_stdin(&devnull);
            }
        }
    }
    #[cfg(windows)]
    #[allow(unsafe_code)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
        // Closes the inherited pipe handles so the parent hook sees EOF immediately after the readiness line.
        unsafe {
            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            if !out.is_null() && out != INVALID_HANDLE_VALUE {
                let _ = CloseHandle(out);
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, INVALID_HANDLE_VALUE);
            }
            if close_stdin {
                let inp = GetStdHandle(STD_INPUT_HANDLE);
                if !inp.is_null() && inp != INVALID_HANDLE_VALUE {
                    let _ = CloseHandle(inp);
                    let _ = SetStdHandle(STD_INPUT_HANDLE, INVALID_HANDLE_VALUE);
                }
            }
        }
    }
}

fn write_readiness_line(payload: &Lossless) -> io::Result<()> {
    let mut line = js::stringify_lossless(payload);
    line.push('\n');
    let mut out = io::stdout().lock();
    out.write_all(line.as_bytes())?;
    out.flush()
}

/// Runs the detached receiver process (`asb codex-hook --receive`).
/// Reads one JSON event line from stdin while keeping stdin open to detect starter disconnect before readiness.
pub async fn run_receiver_process(env: Env, platform: Platform) -> ! {
    let mut stdin_reader = std::io::BufReader::new(io::stdin());
    let mut first_line = String::new();
    let event = match stdin_reader.read_line(&mut first_line) {
        Ok(_) => match parse_hook_event(&first_line) {
            Ok(ev) => ev,
            Err(err) => {
                log_error(&err.to_string());
                exit(1);
            }
        },
        Err(err) => {
            log_error(&err.to_string());
            exit(1);
        }
    };
    let (eof_tx, eof_rx) = oneshot::channel::<()>();
    let _ = std::thread::Builder::new().name("asb-hook-stdin".into()).spawn(move || {
        let mut buf = [0u8; 64];
        loop {
            match stdin_reader.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let _ = eof_tx.send(());
                    return;
                }
                Ok(_) => {}
            }
        }
    });

    let paths = match HookPaths::from_env(&env, platform) {
        Ok(p) => p,
        Err(err) => {
            log_error(&err.to_string());
            exit(1);
        }
    };

    let bridge = match Bridge::open_codex(
        &event.session_id,
        &paths.config_dir,
        &paths.state_dir,
        &paths.ipc_path,
        Some(env.clone()),
        None,
    ) {
        Ok(b) => b,
        Err(err) => {
            log_error(&err.to_string());
            exit(1);
        }
    };

    struct State {
        bridge: Bridge,
        unwatch: RefCell<Option<Rc<dyn Fn()>>>,
        closing: Cell<bool>,
        ready: Cell<bool>,
        starter_gone: Cell<bool>,
        startup_settled: Cell<bool>,
    }

    impl State {
        async fn close(self: &Rc<Self>) -> ! {
            if self.closing.replace(true) {
                std::future::pending::<()>().await;
                unreachable!()
            }
            if let Some(unwatch) = self.unwatch.borrow_mut().take() {
                unwatch();
            }
            let _ = self.bridge.close().await;
            // Let a startup future whose result is already ready write its error line before exit(0),
            // without holding shutdown if startup is still waiting on Codex.
            for _ in 0..8 {
                if self.startup_settled.get() || self.starter_gone.get() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            exit(0);
        }
    }

    let state = Rc::new(State {
        bridge,
        unwatch: RefCell::new(None),
        closing: Cell::new(false),
        ready: Cell::new(false),
        starter_gone: Cell::new(false),
        startup_settled: Cell::new(false),
    });

    // First SIGTERM/SIGINT starts graceful close; a second signal of the same kind ends the process immediately.
    let _ = install_once_signals(
        true,
        Rc::new({
            let st = Rc::clone(&state);
            move || {
                let closing = Rc::clone(&st);
                spawn_local(async move {
                    closing.close().await;
                });
            }
        }),
    );

    // Monitor stdin EOF: before readiness it means the hook process died (disconnect); after readiness it means nothing.
    {
        let st = Rc::clone(&state);
        spawn_local(async move {
            let _ = eof_rx.await;
            st.starter_gone.set(true);
            if !st.ready.get() {
                st.close().await;
            }
        });
    }

    let st_start = Rc::clone(&state);
    spawn_local(async move {
        let state = st_start;
        let startup: io::Result<()> = async {
            let target = discover_target(&paths.codex_home, &paths.ipc_path, &event.session_id, platform).await?;
            state.bridge.set_target(&target)?;
            let st_runtime = Rc::clone(&state);
            let st_disc = Rc::clone(&state);
            let unwatch = watch_codex(
                &target,
                &event.session_id,
                Rc::new(move |rt| {
                    if let Some(fut) = st_runtime.bridge.update_runtime(&rt, false)? {
                        spawn_local(fut);
                    }
                    Ok(())
                }),
                Rc::new(move || {
                    let st = Rc::clone(&st_disc);
                    spawn_local(async move {
                        st.close().await;
                    });
                }),
                Some(env.clone()),
            )
            .await
            .map_err(|e| e.into_io())?;
            state.unwatch.replace(Some(unwatch));

            // socketDirectory runs BEFORE uuid.parse(event.generation) (hook.ts argument evaluation order).
            let sock_dir = if platform.is_windows() {
                String::new()
            } else {
                socket_directory(&paths.config_dir, &env, platform)?
            };
            let gen_val = event.generation.as_deref().map(|g| Lossless::String(Units::from(g)));
            let parsed_gen = zod::uuid().parse(gen_val.as_ref()).map_err(io::Error::from)?;
            let Lossless::String(gen_units) = parsed_gen else { unreachable!("uuid schema") };
            let generation = gen_units.to_string_lossy();

            state.bridge.start(&sock_dir, &event.cwd, Some(&generation)).await?;
            if state.closing.get() {
                return Err(io::Error::other("Codex disconnected during receiver startup"));
            }
            if state.starter_gone.get() {
                return Err(io::Error::other("Session starter disconnected before readiness"));
            }
            state.ready.set(true);
            let send_res = write_readiness_line(&Lossless::from(json!({ "ready": true })));
            detach_receiver_stdio(true);
            state.startup_settled.set(true);
            if send_res.is_err() {
                state.close().await;
            }
            Ok(())
        }
        .await;

        if let Err(err) = startup {
            if !state.starter_gone.get() {
                let _ = write_readiness_line(&Lossless::from(json!({ "error": err.to_string() })));
                detach_receiver_stdio(true);
            }
            state.startup_settled.set(true);
            state.close().await;
        }
    });

    // Stay alive until SIGTERM, SIGINT, or Codex disconnect runs `state.close()`.
    std::future::pending::<()>().await;
    unreachable!()
}

/// Runs `SessionStart` or `SessionEnd` hook logic for one Codex task.
pub async fn run_hook(event: &HookEvent, env: &Env, platform: Platform) -> io::Result<()> {
    let paths = HookPaths::from_env(env, platform)?;
    let state = Bridge::open_codex(
        &event.session_id,
        &paths.config_dir,
        &paths.state_dir,
        &paths.ipc_path,
        Some(env.clone()),
        None,
    )?;

    let res = async {
        if event.hook_event_name == "SessionEnd" {
            let Some(owner) = state.end_session()? else {
                return Ok(());
            };
            if let Err((code, msg)) = check_pid_i64(owner.pid) {
                if code == "ESRCH" {
                    return Ok(());
                }
                return Err(io::Error::other(msg));
            }
            if process_start_i64(owner.pid).await? != owner.proc_start {
                return Ok(());
            }
            let owner_pid = u32::try_from(owner.pid).map_err(|_| {
                io::Error::other(format!(
                    "The \"pid\" argument must be of type number. Received type number ({})",
                    owner.pid
                ))
            })?;
            // Send end notices before SIGTERM (Windows terminates immediately without running receiver close()).
            if let Some(active) = receiver(&paths.config_dir, &event.session_id)? {
                state.finish_session(&peer_address(&active.messaging_socket_path)).await?;
            }
            kill_pid_term(owner_pid)?;
            let deadline = Instant::now() + Duration::from_secs(2);
            while receiver(&paths.config_dir, &event.session_id)?.is_some() && Instant::now() < deadline {
                sleep(Duration::from_millis(25)).await;
            }
            if platform.is_windows() {
                remove_receiver_files(&paths.config_dir, owner_pid, &owner.proc_start);
            }
            if receiver(&paths.config_dir, &event.session_id)?.is_some() {
                return Err(io::Error::other("Receiver did not stop"));
            }
            return Ok(());
        }

        remove_stale_receivers(&paths.config_dir, &event.session_id, "codex-asb-bridge").await?;
        if let Some(active) = receiver(&paths.config_dir, &event.session_id)? {
            let Some(recorded) = active.proc_start.as_deref() else {
                return Err(io::Error::other("Receiver process identity changed"));
            };
            if process_start(active.pid).await? != recorded {
                return Err(io::Error::other("Receiver process identity changed"));
            }
            return Ok(());
        }
        let generation = state.begin_session(None)?.ok_or_else(|| io::Error::other("Failed to begin session"))?;
        start_receiver(&state, event, &generation, &paths, env).await
    }
    .await;

    let close_res = state.close().await;
    close_res?;
    res
}

async fn start_receiver(
    state: &Bridge,
    event: &HookEvent,
    generation: &str,
    paths: &HookPaths,
    env: &Env,
) -> io::Result<()> {
    match launch_receiver(event, generation, env).await {
        Ok(()) => Ok(()),
        Err(error) => {
            // A concurrent starter replaced this generation or claimed the receiver first: its receiver is the one to keep.
            let deadline = Instant::now() + Duration::from_secs(10);
            while let Some(session) = state.session()? {
                let other_gen = session.generation != generation;
                let owner_running = session.pid.is_some_and(|pid| check_pid_i64(pid).is_ok());
                if session.active == 0 || (!other_gen && !owner_running) || Instant::now() >= deadline {
                    break;
                }
                if live(&paths.config_dir, &event.session_id).await {
                    return Ok(());
                }
                sleep(Duration::from_millis(50)).await;
            }
            Err(error)
        }
    }
}

async fn launch_receiver(event: &HookEvent, generation: &str, env: &Env) -> io::Result<()> {
    let exe = asb_core::program::own_program()?;
    let mut cmd = Command::new(exe);
    cmd.arg(CODEX_HOOK_COMMAND)
        .arg(CODEX_HOOK_RECEIVE_FLAG)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    detach(cmd.as_std_mut());

    let mut child = start_with(&mut cmd, Command::as_std_mut, Command::spawn)
        .map_err(|err| io::Error::new(err.kind(), bun::spawn_message(&err, &exe.to_string_lossy())))?;
    let child_pid = child.id();
    let mut child_stdin = child.stdin.take().ok_or_else(|| io::Error::other("Missing receiver stdin"))?;
    let child_stdout = child.stdout.take().ok_or_else(|| io::Error::other("Missing receiver stdout"))?;

    let mut payload = IndexMap::new();
    payload.insert("session_id".into(), Units::from(event.session_id.as_str()).into());
    payload.insert("cwd".into(), Units::from(event.cwd.as_str()).into());
    payload.insert("hook_event_name".into(), Units::from(event.hook_event_name.as_str()).into());
    payload.insert("generation".into(), Units::from(generation).into());
    let mut line = js::stringify_lossless(&Lossless::Object(payload));
    line.push('\n');

    let died = || io::Error::other("Receiver exited before readiness");
    // `child_stdin` stays open until the reply: its end tells the receiver that the starter died.
    let reply = timeout(Duration::from_secs(10), async {
        child_stdin.write_all(line.as_bytes()).await?;
        let mut reply = String::new();
        BufReader::new(child_stdout).read_line(&mut reply).await?;
        io::Result::Ok(reply)
    });
    let outcome = match reply.await {
        Err(_) => Err(io::Error::other("Receiver startup timed out")),
        Ok(Err(_)) => Err(died()),
        Ok(Ok(reply)) if reply.is_empty() => Err(died()),
        Ok(Ok(reply)) => match parse_json(&reply).ok().and_then(|raw| readiness_schema().fit(&raw)) {
            None => Err(io::Error::other("Invalid receiver readiness")),
            Some(message) if message.get("ready") == Some(&Lossless::Bool(true)) => Ok(()),
            Some(message) => Err(io::Error::other(text_of(&message, "error").unwrap_or_default())),
        },
    };

    drop(child_stdin);
    if outcome.is_err() {
        if let Some(pid) = child_pid {
            let _ = kill_pid_term(pid);
        } else {
            let _ = child.start_kill();
        }
    }
    outcome
}

fn read_safe_ended_at(row: &rusqlite::Row<'_>, col_idx: usize, now: i64) -> Option<i64> {
    match row.get_ref(col_idx).ok()? {
        ValueRef::Integer(n) if n > 0 && n <= now => Some(n),
        ValueRef::Real(f)
            if f.is_finite() && f.fract() == 0.0 && f > 0.0 && f <= (now as f64) && f <= 9_007_199_254_740_991.0 =>
        {
            Some(f as i64)
        }
        _ => None,
    }
}

/// Revives receivers of previously registered threads that Codex loaded again, and prunes state files
/// older than 30 days only when both the loaded-thread list and the registry were read.
/// Returns process exit code (`0` on success, `1` if any thread revival failed).
pub async fn revive(probe_timeout_ms: u64, env: &Env, platform: Platform) -> i32 {
    let paths = match HookPaths::from_env(env, platform) {
        Ok(p) => p,
        Err(err) => {
            log_error(&err.to_string());
            return 1;
        }
    };
    let Ok(files) = asb_core::folder::read_dir_sorted(&paths.state_dir) else {
        return 0;
    };

    let mut app_server_path: Option<String> = None;
    let mut loaded: HashSet<String> = HashSet::new();
    if let Ok(path) = app_server_socket(&paths.codex_home, platform)
        && let Ok(set) = loaded_app_server_threads(&path, platform).await
    {
        loaded = set;
        app_server_path = Some(path);
    }

    let with_receiver: Option<HashSet<String>> = peers(&paths.config_dir).ok().map(|rows| {
        rows.into_iter()
            .filter(|peer| peer.entrypoint.as_deref() == Some("codex-asb-bridge"))
            .map(|peer| peer.session_id)
            .collect()
    });

    let now = js::now_ms();
    let mut newest_end: i64 = 0;
    struct StateCandidate {
        thread_id: String,
        generation: String,
        ended_at: Option<i64>,
    }
    let mut states: Vec<StateCandidate> = Vec::new();
    let uuid_schema = zod::uuid();

    for file in files {
        let Some(stem) = file.strip_suffix(".sqlite") else {
            continue;
        };
        let Some(Lossless::String(id_units)) = uuid_schema.fit(&Units::from(stem).into()) else {
            continue;
        };
        let thread_id = id_units.to_string_lossy();
        if file != format!("{thread_id}.sqlite") {
            continue;
        }
        let db_path = join(&[&paths.state_dir, &file]);
        let inspect: rusqlite::Result<(bool, Option<StateCandidate>)> = (|| {
            let db = Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            db.execute_batch("PRAGMA busy_timeout=5000;")?;

            let mut stmt = db.prepare("SELECT * FROM lifecycle WHERE singleton=1")?;
            let gen_idx = stmt.column_index("generation").ok();
            let active_idx = stmt.column_index("active").ok();
            let ended_idx = stmt.column_index("ended_at").ok();

            let lifecycle: Option<(Option<String>, Option<i64>, Option<i64>)> = stmt
                .query_map([], |row| {
                    let generation = gen_idx.and_then(|i| row.get::<_, Option<String>>(i).ok().flatten());
                    let active = active_idx.and_then(|i| row.get::<_, Option<i64>>(i).ok().flatten());
                    let ended_at = ended_idx.and_then(|i| read_safe_ended_at(row, i, now));
                    Ok((generation, active, ended_at))
                })?
                .next()
                .transpose()?;
            drop(stmt);

            let (generation, active, ended_at) = lifecycle.unwrap_or((None, None, None));
            if let Some(end) = ended_at {
                newest_end = newest_end.max(end);
            }
            let expired = active == Some(0)
                && ended_at.is_some_and(|end| end < now - STATE_RETENTION_MS)
                && app_server_path.is_some()
                && !loaded.contains(&thread_id)
                && with_receiver.as_ref().is_some_and(|set| !set.contains(&thread_id));

            let candidate = if !expired
                && let Some(generation) = generation.filter(|g| !g.is_empty())
                && db.query_row("SELECT 1 FROM transport WHERE singleton=1", [], |_| Ok(())).is_ok()
            {
                Some(StateCandidate { thread_id: thread_id.clone(), generation, ended_at })
            } else {
                None
            };
            Ok((expired, candidate))
        })();

        let Ok((expired, candidate)) = inspect else {
            continue;
        };
        if let Some(cand) = candidate {
            states.push(cand);
        }
        // Database connection is closed above before deleting files (required on Windows).
        if expired {
            for suffix in ["", "-wal", "-shm"] {
                let _ = remove_file(join(&[&paths.state_dir, &format!("{file}{suffix}")]));
            }
        }
    }

    let mut exit_code = 0;
    for cand in states {
        let in_app_server = loaded.contains(&cand.thread_id);
        if (!in_app_server && cand.ended_at.is_none_or(|end| end < newest_end - 30_000))
            || live(&paths.config_dir, &cand.thread_id).await
        {
            continue;
        }
        let cwd_res = if in_app_server {
            let target = crate::host::Target::app_server(app_server_path.as_deref().unwrap_or_default());
            read_codex_cwd(&target, &cand.thread_id, None).await
        } else {
            let target = crate::host::Target::desktop(&paths.ipc_path);
            read_codex_cwd(&target, &cand.thread_id, Some(probe_timeout_ms)).await
        };
        let Ok(cwd) = cwd_res else {
            continue;
        };
        let event_json = js::stringify(&json!({
            "session_id": cand.thread_id,
            "cwd": cwd,
            "hook_event_name": "SessionStart"
        }));
        let Ok(event) = parse_hook_event(&event_json) else {
            continue;
        };
        // Opening and closing the state database sit outside the per-thread catch, so either error stops the sweep.
        let state = match Bridge::open_codex(
            &cand.thread_id,
            &paths.config_dir,
            &paths.state_dir,
            &paths.ipc_path,
            Some(env.clone()),
            None,
        ) {
            Ok(b) => b,
            Err(err) => {
                log_error(&err.to_string());
                return 1;
            }
        };
        let step: io::Result<()> = async {
            if let Some(next) = state.begin_session(Some(&cand.generation))? {
                start_receiver(&state, &event, &next, &paths, env).await?;
            }
            Ok(())
        }
        .await;
        if let Err(err) = step {
            log_error(&format!("Receiver revival for {} failed: {err}", cand.thread_id));
            exit_code = 1;
        }
        if let Err(err) = state.close().await {
            log_error(&err.to_string());
            return 1;
        }
    }
    exit_code
}

/// Entrypoint for `asb codex-hook`, `asb codex-hook --receive`, and `asb codex-hook --revive`.
/// `args` are the arguments AFTER `codex-hook`. Returns the process exit code.
pub async fn run_codex_hook_cli(args: &[String]) -> i32 {
    let env = current_env();
    let platform = Platform::CURRENT;
    match args.first().map(String::as_str) {
        Some(CODEX_HOOK_REVIVE_FLAG) => revive(DEFAULT_REVIVE_PROBE_TIMEOUT_MS, &env, platform).await,
        Some(CODEX_HOOK_RECEIVE_FLAG) => {
            run_receiver_process(env, platform).await;
        }
        _ => {
            let mut raw = Vec::new();
            if let Err(err) = io::stdin().lock().read_to_end(&mut raw) {
                log_error(&err.to_string());
                return 1;
            }
            // Strip a leading UTF-8 BOM and decode lossily so invalid UTF-8 bytes become U+FFFD.
            let body = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw);
            let input = String::from_utf8_lossy(body);
            let event = match parse_hook_event(&input) {
                Ok(ev) => ev,
                Err(err) => {
                    log_error(&err.to_string());
                    return 1;
                }
            };
            match run_hook(&event, &env, platform).await {
                Ok(()) => 0,
                Err(err) => {
                    log_error(&err.to_string());
                    1
                }
            }
        }
    }
}
