//! Shared MCP tool builder, record selection, poll serialization, server loop, socket directory rule,
//! and stdin-EOF adapter for the agy and MiniMax Code servers.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::io;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use asb_core::agy::records::AgyRecord;
use asb_core::js::{Lossless, Units};
use asb_core::path::join;
use asb_core::platform::{Env, Platform};
use asb_core::program::log_error;
use asb_core::safe_file::create_private_dir;
use indexmap::IndexMap;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinHandle, spawn_local};
use tokio::time::{MissedTickBehavior, interval};

use crate::bridge::{Bridge, Policy};
use crate::host::LocalFuture;
use crate::mcp::{
    McpServer, ServerConfig, ToolResult, ToolSpec, annotations_open_world, annotations_readonly, descriptions,
    empty_object_validator, inbox_schema_json, inbox_validator, list_sessions_schema_json, list_sessions_validator,
    send_message_schema_json, send_message_validator, simple_inbox_policy_schema, status_schema_json,
};
use crate::platform::{private_directory, user_id};
use crate::tools::{brief, list_sessions, send_message, status_brief};

/// Bound `Bridge` handle paired with a monotonic binding instance ID so callers can detect
/// when a conversation or session changed across an async poll or elicitation dialog.
#[derive(Clone)]
pub struct BoundBridge {
    pub instance_id: u64,
    pub bridge: Bridge,
}

/// App-specific error messages for the shared four-tool MCP server (`agy` vs `mcode`).
#[derive(Clone, Copy, Debug)]
pub struct TerminalToolTexts {
    pub changed_nothing_sent: &'static str,
    pub no_elicitation: &'static str,
    pub changed_no_policy: &'static str,
}

pub type CurrentBoundFn = Rc<dyn Fn(Option<&Lossless>) -> io::Result<BoundBridge>>;
pub type TickFn = Rc<dyn Fn() -> LocalFuture<'static, io::Result<bool>>>;

/// Builds the exact four MCP tools (`list_sessions`, `send_message`, `status`, `inbox`) shared by agy and mcode.
pub fn build_terminal_tools(
    current_bound: CurrentBoundFn,
    tick: TickFn,
    env: Env,
    texts: TerminalToolTexts,
) -> Vec<ToolSpec> {
    let current = Rc::new({
        let current_bound = Rc::clone(&current_bound);
        let tick = Rc::clone(&tick);
        move |meta: Option<Lossless>| -> LocalFuture<'static, io::Result<BoundBridge>> {
            let current_bound = Rc::clone(&current_bound);
            let tick = Rc::clone(&tick);
            Box::pin(async move {
                let initial = current_bound(meta.as_ref())?;
                let _ = tick().await?;
                let active = current_bound(meta.as_ref())?;
                if active.instance_id != initial.instance_id {
                    return Err(io::Error::other(texts.changed_nothing_sent));
                }
                Ok(active)
            })
        }
    });

    vec![
        ToolSpec {
            name: "list_sessions",
            description: descriptions::AGY_LIST_SESSIONS,
            input_schema_json: list_sessions_schema_json(),
            validator: list_sessions_validator(),
            annotations: Some(annotations_readonly()),
            meta: None,
            handler: Rc::new({
                let current = Rc::clone(&current);
                let env = env.clone();
                move |args, meta, _ctx| {
                    let current = Rc::clone(&current);
                    let env = env.clone();
                    Box::pin(async move {
                        let bound = current(meta).await?;
                        let name_contains = args.get("nameContains").and_then(|v| match v {
                            Lossless::String(u) => Some(u.clone()),
                            _ => None,
                        });
                        let rows = list_sessions(
                            bound.bridge.thread_id(),
                            bound.bridge.config_dir(),
                            name_contains.as_ref(),
                            &env,
                        )
                        .await?;
                        Ok(ToolResult::Json(Lossless::Array(rows)))
                    })
                }
            }),
        },
        ToolSpec {
            name: "send_message",
            description: descriptions::AGY_SEND_MESSAGE,
            input_schema_json: send_message_schema_json(),
            validator: send_message_validator(),
            annotations: Some(annotations_open_world(true)),
            meta: None,
            handler: Rc::new({
                let current = Rc::clone(&current);
                move |args, meta, _ctx| {
                    let current = Rc::clone(&current);
                    Box::pin(async move {
                        let bound = current(meta).await?;
                        let res = send_message(&args, || Ok(bound.bridge))
                            .await
                            .map_err(|err| io::Error::other(err.to_string()))?;
                        Ok(ToolResult::Json(res.to_lossless()))
                    })
                }
            }),
        },
        ToolSpec {
            name: "status",
            description: descriptions::AGY_STATUS,
            input_schema_json: status_schema_json(),
            validator: empty_object_validator(),
            annotations: Some(annotations_readonly()),
            meta: None,
            handler: Rc::new({
                let current = Rc::clone(&current);
                move |_args, meta, _ctx| {
                    let current = Rc::clone(&current);
                    Box::pin(async move {
                        let bound = current(meta).await?;
                        Ok(ToolResult::Json(status_brief(&bound.bridge)?))
                    })
                }
            }),
        },
        ToolSpec {
            name: "inbox",
            description: descriptions::AGY_INBOX,
            input_schema_json: inbox_schema_json(),
            validator: inbox_validator(),
            annotations: Some(annotations_open_world(false)),
            meta: None,
            handler: Rc::new({
                let current = Rc::clone(&current);
                let current_bound = Rc::clone(&current_bound);
                move |args, meta, ctx| {
                    let current = Rc::clone(&current);
                    let current_bound = Rc::clone(&current_bound);
                    Box::pin(async move {
                        let bound = current(meta.clone()).await?;
                        let view = args
                            .get("view")
                            .and_then(|v| match v {
                                Lossless::String(u) => Some(u.to_string_lossy()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        if view == "held" {
                            let held_count = bound.bridge.held()?.len();
                            return Ok(ToolResult::value(json!({ "heldCount": held_count })));
                        }
                        if !ctx.has_elicitation_capability() {
                            return Err(io::Error::other(texts.no_elicitation));
                        }
                        let message =
                            format!("ASB Bridge inbox policy. Currently: {}.", bound.bridge.policy()?.as_str());
                        let answer = ctx.elicit_form(&message, simple_inbox_policy_schema()).await?;
                        let active = current_bound(meta.as_ref())?;
                        if active.instance_id != bound.instance_id {
                            return Err(io::Error::other(texts.changed_no_policy));
                        }
                        if answer.action == "accept" {
                            let raw_pol = answer.content.as_ref().and_then(|c| c.get("policy"));
                            let parsed = Policy::parse(raw_pol)?;
                            active.bridge.set_policy(parsed).await?;
                        }
                        let short = brief(active.bridge.status()?);
                        let mut out = IndexMap::new();
                        out.insert("action".into(), Units::from(answer.action.as_str()).into());
                        if let Lossless::Object(fields) = short {
                            out.extend(fields);
                        }
                        Ok(ToolResult::Json(Lossless::Object(out)))
                    })
                }
            }),
        },
    ]
}

/// Private socket directory for agy and mcode receivers.
/// An empty `XDG_RUNTIME_DIR` counts as unset and uses `/tmp/asb-bridge-socks-<uid>`, with no fallback on failure.
pub fn socket_directory(env: &Env, platform: Platform) -> io::Result<String> {
    let directory = match env.get("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(xdg) => join(&[xdg, "asb-bridge-socks"]),
        None => format!("/tmp/asb-bridge-socks-{}", user_id()),
    };
    create_private_dir(&directory)?;
    private_directory(&directory, platform)?;
    Ok(directory)
}

/// Resolves `CLAUDE_CONFIG_DIR || join(home, ".claude")` (empty string counts as unset).
pub fn config_directory(env: &Env, home: &str) -> String {
    env.get("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).cloned().unwrap_or_else(|| join(&[home, ".claude"]))
}

/// Async reader wrapper that invokes `on_eof` once as soon as the inner stream reaches EOF or errors.
pub struct EofReader<R> {
    inner: R,
    on_eof: Option<Box<dyn FnOnce()>>,
}

impl<R> EofReader<R> {
    pub fn new(inner: R, on_eof: impl FnOnce() + 'static) -> Self {
        Self { inner, on_eof: Some(Box::new(on_eof)) }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for EofReader<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, dst: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = dst.filled().len();
        let remaining = dst.remaining();
        match Pin::new(&mut self.inner).poll_read(cx, dst) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(())) => {
                if remaining > 0
                    && dst.filled().len() == before
                    && let Some(cb) = self.on_eof.take()
                {
                    cb();
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(err)) => {
                if let Some(cb) = self.on_eof.take() {
                    cb();
                }
                Poll::Ready(Err(err))
            }
        }
    }
}

/// Filters hook records to root sessions matching one parent process identity.
pub fn matching_records(records: Vec<AgyRecord>, pid: u32, start_ticks: &str) -> Vec<AgyRecord> {
    // A child shares its root's process identity, but its hook must not move the receiver.
    records
        .into_iter()
        .filter(|row| {
            row.parent_conversation_id.is_none()
                && row.process.as_ref().is_some_and(|p| p.pid == pid && p.start_ticks == start_ticks)
        })
        .collect()
}

/// Returns the most recently updated record (tie-breaking by `created_at_ms`).
pub fn newest_record(mut records: Vec<AgyRecord>) -> Option<AgyRecord> {
    records.sort_by(|a, b| {
        b.state_at_ms
            .partial_cmp(&a.state_at_ms)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.created_at_ms.partial_cmp(&a.created_at_ms).unwrap_or(Ordering::Equal))
    });
    records.into_iter().next()
}

/// Picks the record for the currently bound session, or a newer `SessionStart`, or the newest root record.
pub fn select_bound_record(records: &[AgyRecord], bound: Option<(&str, f64)>) -> Option<AgyRecord> {
    // An unlabelled child can look like a newer root. Do not replace a live binding on activity alone.
    if let Some((bound_id, bound_at)) = bound {
        records.iter().find(|row| row.conversation_id == bound_id).cloned().or_else(|| {
            let starts: Vec<AgyRecord> = records
                .iter()
                .filter(|row| row.event.as_deref() == Some("SessionStart") && row.state_at_ms > bound_at)
                .cloned()
                .collect();
            newest_record(starts)
        })
    } else {
        newest_record(records.to_vec())
    }
}

struct ActivePoll {
    done: Notify,
    result: RefCell<Option<Result<bool, String>>>,
}

/// Serializes concurrent `tick()` calls onto one in-flight poll and lets `close()` wait for it.
#[derive(Default)]
pub struct SharedPoll {
    active: RefCell<Option<Rc<ActivePoll>>>,
}

impl SharedPoll {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn tick(
        self: &Rc<Self>,
        run: impl FnOnce() -> LocalFuture<'static, io::Result<bool>>,
    ) -> io::Result<bool> {
        let active = if let Some(existing) = self.active.borrow().clone() {
            existing
        } else {
            let created = Rc::new(ActivePoll { done: Notify::new(), result: RefCell::new(None) });
            self.active.replace(Some(Rc::clone(&created)));
            let slot = Rc::clone(self);
            let task_poll = Rc::clone(&created);
            let fut = run();
            spawn_local(async move {
                let res = fut.await.map_err(|e| e.to_string());
                slot.active.replace(None);
                task_poll.result.replace(Some(res));
                task_poll.done.notify_waiters();
            });
            created
        };
        loop {
            if let Some(res) = active.result.borrow().as_ref() {
                return res.clone().map_err(io::Error::other);
            }
            active.done.notified().await;
        }
    }

    pub async fn wait(&self) {
        let active = self.active.borrow().clone();
        if let Some(active) = active {
            loop {
                if active.result.borrow().is_some() {
                    break;
                }
                active.done.notified().await;
            }
        }
    }
}

pub type CleanupFn = Rc<dyn Fn(bool) -> LocalFuture<'static, ()>>;
pub type BeforePollFn = Box<dyn FnOnce() -> LocalFuture<'static, io::Result<()>>>;
pub type InstallSignalsFn = Box<dyn FnOnce(Rc<dyn Fn()>) -> Vec<AbortHandle>>;

/// App-specific hooks for the shared agy and mcode MCP stdio server loop.
pub struct TerminalServerSpec {
    pub current_bound: CurrentBoundFn,
    pub tick: TickFn,
    pub cleanup: CleanupFn,
    pub before_poll: Option<BeforePollFn>,
    pub install_signals: InstallSignalsFn,
    pub env: Env,
    pub texts: TerminalToolTexts,
    pub poll_failed_msg: &'static str,
    pub poll_interval: Duration,
    pub wait_calls_on_close: bool,
}

/// Runs the shared MCP stdio server loop (shutdown-once, EOF detection, optional pre-poll step, and poll timer).
pub async fn run_terminal_server_io<R, W>(spec: TerminalServerSpec, reader: R, writer: W) -> io::Result<()>
where
    R: AsyncRead + Unpin + 'static,
    W: AsyncWrite + Unpin + 'static,
{
    let closing = Rc::new(Cell::new(false));
    let close_notify = Rc::new(Notify::new());
    let timer_handle: Rc<RefCell<Option<AbortHandle>>> = Rc::new(RefCell::new(None));
    let shutdown_task: Rc<RefCell<Option<JoinHandle<()>>>> = Rc::new(RefCell::new(None));
    let server_weak: Rc<RefCell<Option<Weak<McpServer>>>> = Rc::new(RefCell::new(None));

    let shutdown: Rc<dyn Fn(bool)> = Rc::new({
        let closing = Rc::clone(&closing);
        let close_notify = Rc::clone(&close_notify);
        let timer_handle = Rc::clone(&timer_handle);
        let shutdown_task = Rc::clone(&shutdown_task);
        let server_weak = Rc::clone(&server_weak);
        let cleanup = Rc::clone(&spec.cleanup);
        move |disconnected: bool| {
            if closing.replace(true) {
                return;
            }
            close_notify.notify_waiters();
            if let Some(h) = timer_handle.borrow_mut().take() {
                h.abort();
            }
            let cleanup = Rc::clone(&cleanup);
            let srv = server_weak.borrow().as_ref().and_then(Weak::upgrade);
            let handle = spawn_local(async move {
                cleanup(disconnected).await;
                if let Some(s) = srv {
                    s.close();
                }
            });
            shutdown_task.replace(Some(handle));
        }
    });

    let disconnect: Rc<dyn Fn()> = Rc::new({
        let sd = Rc::clone(&shutdown);
        move || sd(true)
    });

    let tools = build_terminal_tools(spec.current_bound, Rc::clone(&spec.tick), spec.env, spec.texts);
    let server = Rc::new(McpServer::new(
        ServerConfig {
            instructions: "Message other agents.",
            on_close: Some(Rc::clone(&disconnect)),
            wait_calls_on_close: spec.wait_calls_on_close,
            ..ServerConfig::default()
        },
        tools,
    ));
    server_weak.replace(Some(Rc::downgrade(&server)));

    let signal_handles = (spec.install_signals)(Rc::clone(&disconnect));

    let eof_reader = EofReader::new(reader, {
        let d = Rc::clone(&disconnect);
        move || d()
    });
    let server_task = spawn_local({
        let s = Rc::clone(&server);
        async move { s.run(eof_reader, writer).await }
    });

    // Yield once so the stdio transport starts listening before pre-poll setup or polling begins.
    tokio::task::yield_now().await;

    if !closing.get()
        && let Some(before) = spec.before_poll
    {
        let before_res = tokio::select! {
            biased;
            () = close_notify.notified() => Ok(()),
            res = before() => res,
        };
        if let Err(err) = before_res {
            for h in signal_handles {
                h.abort();
            }
            server_task.abort();
            return Err(err);
        }
    }

    if !closing.get() {
        let tick = Rc::clone(&spec.tick);
        let sd = Rc::clone(&shutdown);
        let cl = Rc::clone(&closing);
        let poll_interval = spec.poll_interval;
        let poll_failed_msg = spec.poll_failed_msg;
        let handle = spawn_local(async move {
            let mut ticker = interval(poll_interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                if cl.get() {
                    break;
                }
                let tick = Rc::clone(&tick);
                let sd_tick = Rc::clone(&sd);
                spawn_local(async move {
                    match tick().await {
                        Ok(true) => {}
                        Ok(false) => sd_tick(false),
                        Err(_) => log_error(poll_failed_msg),
                    }
                });
            }
        })
        .abort_handle();
        timer_handle.replace(Some(handle));
    }

    let server_res = server_task.await.map_err(|e| io::Error::other(e.to_string()))?;
    disconnect();
    let pending_shutdown = shutdown_task.borrow_mut().take();
    if let Some(handle) = pending_shutdown {
        let _ = handle.await;
    }
    for h in signal_handles {
        h.abort();
    }
    let _ = server_res?;
    Ok(())
}
