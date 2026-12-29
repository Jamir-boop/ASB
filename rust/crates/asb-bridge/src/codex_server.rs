//! Codex MCP server over stdio (`asb codex-mcp`): port of `bridge/src/server.ts`.
//! Registers the five Codex tools (`session_start`, `list_sessions`, `send_message`, `status`, `inbox`),
//! resolves caller thread identity from `_meta`, and schedules non-overlapping post-restart revive sweeps.

use std::cell::RefCell;
use std::io;
use std::process::Stdio;
use std::rc::Rc;
use std::time::Duration;

use asb_core::js::{self, Lossless, Units};
use asb_core::platform::{Env, Platform, current_env};
use asb_core::process::{error_code, start_with};
use asb_core::program::log_error;
use asb_core::runtime_text::bun;
use indexmap::IndexMap;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::process::Command;
use tokio::task::{AbortHandle, JoinHandle, spawn_local};
use tokio::time::sleep;

use crate::bridge::{Bridge, Policy};
use crate::codex_hook::{CODEX_HOOK_COMMAND, CODEX_HOOK_REVIVE_FLAG, HookPaths};
use crate::host::LocalFuture;
pub use crate::mcp::caller_thread;
use crate::mcp::{
    CloseReason, McpServer, ServerConfig, StdinReader, StdoutWriter, ToolResult, ToolSpec, annotations_open_world,
    annotations_readonly, codex_inbox_policy_schema, descriptions, empty_object_validator, hidden_ui_meta,
    inbox_schema_json, inbox_validator, list_sessions_schema_json, list_sessions_validator, send_message_schema_json,
    send_message_validator, session_start_schema_json, session_start_validator, status_schema_json,
};
use crate::tools::{brief, list_sessions, send_message, status_brief};

/// Post-restart revival sweep delays in milliseconds (1 s, 5 s, 15 s, 60 s).
pub const REVIVE_DELAYS_MS: [u64; 4] = [1_000, 5_000, 15_000, 60_000];

/// Instructions advertised by the Codex MCP server (copied into every tool description by Codex).
pub const CODEX_SERVER_INSTRUCTIONS: &str = "Message other agents.";

/// Opens a `Bridge` instance for one Codex thread UUID.
pub type BridgeOpener = Rc<dyn Fn(&str) -> io::Result<Bridge>>;

/// Starts the session receiver for `(thread_id, cwd)` (invoked by `session_start`).
pub type StartReceiverFn = Rc<dyn Fn(String, String) -> LocalFuture<'static, io::Result<()>>>;

/// Spawns `[own_program, "codex-hook"]` with a `SessionStart` event on stdin.
pub async fn spawn_session_start(thread_id: &str, cwd: &str, env: &Env) -> io::Result<()> {
    let exe = asb_core::program::own_program()?;
    let mut cmd = Command::new(exe);
    cmd.arg(CODEX_HOOK_COMMAND)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = start_with(&mut cmd, Command::as_std_mut, Command::spawn)
        .map_err(|err| io::Error::new(err.kind(), bun::spawn_message(&err, &exe.to_string_lossy())))?;
    if let Some(mut stdin) = child.stdin.take() {
        let payload = js::stringify(&json!({
            "session_id": thread_id,
            "cwd": cwd,
            "hook_event_name": "SessionStart"
        }));
        // Ignore write errors if the hook exited early so its stderr message is reported below.
        let _ = stdin.write_all(payload.as_bytes()).await;
        drop(stdin);
    }
    let output = child.wait_with_output().await.map_err(|err| {
        if error_code(&err) == "ECHILD" { io::Error::other(bun::NO_EXIT_STATUS.message) } else { err }
    })?;
    if output.status.code() != Some(0) {
        let text = String::from_utf8_lossy(&output.stderr);
        let trimmed = js::trim(&text);
        return Err(io::Error::other(if trimmed.is_empty() { "Session receiver hook failed" } else { trimmed }));
    }
    Ok(())
}

/// Builds the 5 Codex MCP tools (`session_start`, `list_sessions`, `send_message`, `status`, `inbox`)
/// with injectable bridge opener and receiver starter so unit/recorded tests reuse the exact real tool handlers.
pub fn build_codex_tools(
    config_dir: String,
    env: Env,
    bound_bridge: Rc<RefCell<Option<Bridge>>>,
    open_bridge: BridgeOpener,
    start_receiver: StartReceiverFn,
) -> Vec<ToolSpec> {
    let current = Rc::new({
        let bound_bridge = Rc::clone(&bound_bridge);
        move |meta: Option<&Lossless>| -> io::Result<Bridge> {
            let id = caller_thread(meta)?;
            if let Some(existing) = bound_bridge.borrow().as_ref() {
                if existing.thread_id() != id {
                    return Err(io::Error::other("This MCP process is already bound to another Codex task"));
                }
                return Ok(existing.clone());
            }
            let bridge = open_bridge(&id)?;
            bound_bridge.replace(Some(bridge.clone()));
            Ok(bridge)
        }
    });

    vec![
        ToolSpec {
            name: "session_start",
            description: descriptions::CODEX_SESSION_START,
            input_schema_json: session_start_schema_json(),
            validator: session_start_validator(),
            annotations: None,
            meta: Some(hidden_ui_meta()),
            handler: Rc::new({
                let current = Rc::clone(&current);
                move |args, meta, _ctx| {
                    let current = Rc::clone(&current);
                    let start_receiver = Rc::clone(&start_receiver);
                    Box::pin(async move {
                        let thread_id = current(meta.as_ref())?.thread_id().to_owned();
                        let cwd = args
                            .get("cwd")
                            .and_then(|v| match v {
                                Lossless::String(u) => Some(u.to_string_lossy()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        start_receiver(thread_id, cwd).await?;
                        Ok(ToolResult::Empty)
                    })
                }
            }),
        },
        ToolSpec {
            name: "list_sessions",
            description: descriptions::CODEX_LIST_SESSIONS,
            input_schema_json: list_sessions_schema_json(),
            validator: list_sessions_validator(),
            annotations: Some(annotations_readonly()),
            meta: None,
            handler: Rc::new({
                let config_dir = config_dir.clone();
                let env = env.clone();
                move |args, meta, _ctx| {
                    let config_dir = config_dir.clone();
                    let env = env.clone();
                    Box::pin(async move {
                        // list_sessions opens no Bridge; only reads callerThread(meta).
                        let caller = caller_thread(meta.as_ref())?;
                        let name_contains = args.get("nameContains").and_then(|v| match v {
                            Lossless::String(u) => Some(u.clone()),
                            _ => None,
                        });
                        let rows = list_sessions(&caller, &config_dir, name_contains.as_ref(), &env).await?;
                        Ok(ToolResult::Json(Lossless::Array(rows)))
                    })
                }
            }),
        },
        ToolSpec {
            name: "send_message",
            description: descriptions::CODEX_SEND_MESSAGE,
            input_schema_json: send_message_schema_json(),
            validator: send_message_validator(),
            annotations: Some(annotations_open_world(true)),
            meta: None,
            handler: Rc::new({
                let current = Rc::clone(&current);
                move |args, meta, _ctx| {
                    let current = Rc::clone(&current);
                    Box::pin(async move {
                        // send_message validates its arguments before calling `current(meta)`.
                        let res = send_message(&args, || current(meta.as_ref()))
                            .await
                            .map_err(|err| io::Error::other(err.to_string()))?;
                        Ok(ToolResult::Json(res.to_lossless()))
                    })
                }
            }),
        },
        ToolSpec {
            name: "status",
            description: descriptions::CODEX_STATUS,
            input_schema_json: status_schema_json(),
            validator: empty_object_validator(),
            annotations: Some(annotations_readonly()),
            meta: None,
            handler: Rc::new({
                let current = Rc::clone(&current);
                move |_args, meta, _ctx| {
                    let current = Rc::clone(&current);
                    Box::pin(async move {
                        let bridge = current(meta.as_ref())?;
                        Ok(ToolResult::Json(status_brief(&bridge)?))
                    })
                }
            }),
        },
        ToolSpec {
            name: "inbox",
            description: descriptions::CODEX_INBOX,
            input_schema_json: inbox_schema_json(),
            validator: inbox_validator(),
            annotations: Some(annotations_open_world(false)),
            meta: None,
            handler: Rc::new({
                let current = Rc::clone(&current);
                move |args, meta, ctx| {
                    let current = Rc::clone(&current);
                    Box::pin(async move {
                        let bridge = current(meta.as_ref())?;
                        let view = args
                            .get("view")
                            .and_then(|v| match v {
                                Lossless::String(u) => Some(u.to_string_lossy()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        if view == "policy" {
                            let message = format!(
                                "ASB Bridge. Inbox of this Codex task. Currently: {}. Accept also delivers held messages. Refuse discards them.",
                                bridge.policy()?.as_str()
                            );
                            let answer = ctx.elicit_form(&message, codex_inbox_policy_schema()).await?;
                            if answer.action == "accept" {
                                let raw_pol = answer.content.as_ref().and_then(|c| c.get("policy"));
                                let parsed = Policy::parse(raw_pol)?;
                                bridge.set_policy(parsed).await?;
                            }
                            let short = brief(bridge.status()?);
                            let mut out = IndexMap::new();
                            out.insert("action".into(), Units::from(answer.action.as_str()).into());
                            if let Lossless::Object(fields) = short {
                                out.extend(fields);
                            }
                            return Ok(ToolResult::Json(Lossless::Object(out)));
                        }
                        let held = bridge.held()?;
                        if held.is_empty() {
                            return Ok(ToolResult::value(json!({ "heldCount": 0 })));
                        }
                        let mut out = IndexMap::new();
                        out.insert("heldCount".into(), Lossless::Number(held.len() as f64));
                        out.insert(
                            "instruction".into(),
                            Units::from(
                                "Held input only releases after the user changes the policy. Open inbox with view: policy.",
                            )
                            .into(),
                        );
                        Ok(ToolResult::Json(Lossless::Object(out)))
                    })
                }
            }),
        },
    ]
}

/// Builds the production 5 Codex MCP tools backed by `Bridge::open_codex` and `spawn_session_start`.
pub fn codex_tools(paths: &HookPaths, env: &Env, bound_bridge: Rc<RefCell<Option<Bridge>>>) -> Vec<ToolSpec> {
    let paths_c = paths.clone();
    let env_c = env.clone();
    let open_bridge: BridgeOpener = Rc::new(move |thread_id: &str| {
        Bridge::open_codex(
            thread_id,
            &paths_c.config_dir,
            &paths_c.state_dir,
            &paths_c.ipc_path,
            Some(env_c.clone()),
            None,
        )
    });
    let env_s = env.clone();
    let start_receiver: StartReceiverFn = Rc::new(move |thread_id: String, cwd: String| {
        let env_s = env_s.clone();
        Box::pin(async move { spawn_session_start(&thread_id, &cwd, &env_s).await })
    });
    build_codex_tools(paths.config_dir.clone(), env.clone(), bound_bridge, open_bridge, start_receiver)
}

/// Schedules non-overlapping `[own_program, "codex-hook", "--revive"]` sweeps at `delays_ms`
/// (stderr inherited; each spawned sweep is reaped immediately when it exits, and future timers
/// are cancelled on drop so idle timers never keep the process alive).
pub struct ReviveSchedule {
    handles: Vec<AbortHandle>,
    active_sweep: Rc<RefCell<Option<JoinHandle<()>>>>,
}

impl ReviveSchedule {
    pub fn start(delays_ms: &[u64], env: Env) -> Self {
        let active_sweep: Rc<RefCell<Option<JoinHandle<()>>>> = Rc::new(RefCell::new(None));
        let mut handles = Vec::with_capacity(delays_ms.len());
        for &delay_ms in delays_ms {
            let rev = Rc::clone(&active_sweep);
            let env_c = env.clone();
            let handle = spawn_local(async move {
                sleep(Duration::from_millis(delay_ms)).await;
                let still_running = rev.borrow().as_ref().is_some_and(|h| !h.is_finished());
                if still_running {
                    return;
                }
                let Ok(exe) = asb_core::program::own_program() else {
                    return;
                };
                let mut cmd = Command::new(exe);
                cmd.arg(CODEX_HOOK_COMMAND)
                    .arg(CODEX_HOOK_REVIVE_FLAG)
                    .env_clear()
                    .envs(&env_c)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::inherit());
                if let Ok(mut child) = start_with(&mut cmd, Command::as_std_mut, Command::spawn) {
                    let waiter = spawn_local(async move {
                        let _ = child.wait().await;
                    });
                    rev.replace(Some(waiter));
                }
            })
            .abort_handle();
            handles.push(handle);
        }
        Self { handles, active_sweep }
    }

    pub fn cancel(&mut self) {
        for handle in self.handles.drain(..) {
            handle.abort();
        }
    }

    /// Takes the currently running sweep task handle (if any) so shutdown can wait for it.
    pub fn take_active(&self) -> Option<JoinHandle<()>> {
        self.active_sweep.borrow_mut().take()
    }
}

impl Drop for ReviveSchedule {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Runs the Codex MCP server over an arbitrary async `(reader, writer)` pair (used by both stdio CLI and tests).
pub async fn run_codex_server_io<R, W>(
    reader: R,
    writer: W,
    env: Env,
    platform: Platform,
    revive_delays_ms: &[u64],
) -> io::Result<CloseReason>
where
    R: AsyncRead + Unpin + 'static,
    W: AsyncWrite + Unpin + 'static,
{
    let paths = HookPaths::from_env(&env, platform)?;
    let bound_bridge: Rc<RefCell<Option<Bridge>>> = Rc::new(RefCell::new(None));
    let tools = codex_tools(&paths, &env, Rc::clone(&bound_bridge));
    let schedule = Rc::new(RefCell::new(ReviveSchedule::start(revive_delays_ms, env)));

    let sched_close = Rc::clone(&schedule);
    let bridge_close = Rc::clone(&bound_bridge);
    let server = McpServer::new(
        ServerConfig {
            instructions: CODEX_SERVER_INSTRUCTIONS,
            on_close: Some(Rc::new(move || {
                sched_close.borrow_mut().cancel();
                let bridge = bridge_close.borrow().clone();
                spawn_local(async move {
                    if let Some(b) = bridge
                        && b.close().await.is_err()
                    {
                        log_error("Bridge shutdown failed.");
                    }
                });
            })),
            ..ServerConfig::default()
        },
        tools,
    );

    // On normal stdin EOF, cancel remaining timers and wait for any already-running sweep before exiting.
    let reason = server.run(reader, writer).await?;
    let active_sweep = {
        let mut sched = schedule.borrow_mut();
        sched.cancel();
        sched.take_active()
    };
    if let Some(handle) = active_sweep {
        let _ = handle.await;
    }
    Ok(reason)
}

/// Entrypoint for `asb codex-mcp`. Returns the process exit code.
pub async fn run_codex_mcp_cli() -> i32 {
    let env = current_env();
    let platform = Platform::CURRENT;
    match run_codex_server_io(StdinReader::spawn(), StdoutWriter, env, platform, &REVIVE_DELAYS_MS).await {
        Ok(_) => 0,
        Err(err) => {
            log_error(&err.to_string());
            1
        }
    }
}
