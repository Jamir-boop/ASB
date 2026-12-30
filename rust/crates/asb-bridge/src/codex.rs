//! Codex transport discovery, observer reconnect (`watch_codex`), and unified Desktop/app-server operations.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{self, ErrorKind};
use std::rc::Rc;
use std::time::Duration;

use asb_core::path::{basename, dirname, join, resolve};
use asb_core::platform::{Env, Platform, current_env};
use asb_core::program::exit;
use asb_core::runtime_text::{SystemCall as _, uninterrupted};
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep};

use crate::app_server::{AppServer, AppServerError, WaitForApproval, WaitForQuestion, with_app_server};
use crate::approval::{RETRY_DELAY, wait_for_decision, wait_for_question};
use crate::codex_ipc::{
    StateCallback, deliver_to_desktop, read_desktop_cwd, read_desktop_inputs, read_desktop_runtime, watch_desktop,
};
use crate::engine_client::engine_runtime;
use crate::host::{
    CODEX_RECEIVER_ERROR, Delivered, Delivery, DeliveryError, Host, Inputs, LocalFuture, Runtime, Target,
};
use crate::platform::{check_socket_file, private_directory};

/// Resolves the Codex app-server control socket path for `codex_home`.
pub fn app_server_socket(codex_home: &str, platform: Platform) -> io::Result<String> {
    let path = join(&[codex_home, "app-server-control", "app-server-control.sock"]);
    // Windows: no symbolic-link resolution; the socket file is a reparse point.
    if platform.is_windows() {
        check_socket_file(&path, platform)?;
        return Ok(path);
    }
    let dir = dirname(&path);
    private_directory(dir, platform)?;
    let info = uninterrupted(|| fs::symlink_metadata(&path)).with_path("lstat", &path)?;
    let destination = if info.file_type().is_symlink() {
        let link = uninterrupted(|| fs::read_link(&path)).with_path("readlink", &path)?;
        resolve(dir, &[&link.to_string_lossy()])
    } else {
        path
    };
    let dest_dir = dirname(&destination);
    let real_dir = uninterrupted(|| fs::canonicalize(dest_dir)).with_path("lstat", dest_dir)?;
    Ok(join(&[&real_dir.to_string_lossy(), basename(&destination)]))
}

/// Discovers whether `thread_id` is served by the Codex app-server or falls back to Desktop IPC.
pub async fn discover_target(
    codex_home: &str,
    ipc_path: &str,
    thread_id: &str,
    platform: Platform,
) -> io::Result<Target> {
    let attempt: Result<Target, AppServerError> = async {
        let socket_path = app_server_socket(codex_home, platform)?;
        let target = Target::app_server(socket_path);
        let _ =
            with_app_server(&target.path, thread_id, |server| async move { server.runtime().await }, None, platform)
                .await?;
        Ok(target)
    }
    .await;

    match attempt {
        Ok(target) => Ok(target),
        Err(err) => {
            let missing = match &err {
                AppServerError::NoServer(_) => true,
                AppServerError::Io(error) => matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused),
                _ => false,
            };
            if !missing && !err.is_thread_unavailable() {
                return Err(err.into_io());
            }
            Ok(Target::desktop(ipc_path))
        }
    }
}

fn reconnectable(error: &AppServerError) -> bool {
    use ErrorKind::{BrokenPipe, ConnectionRefused, ConnectionReset, NotFound};
    match error {
        AppServerError::Disconnected(_) | AppServerError::NoServer(_) => true,
        AppServerError::Io(error) => {
            matches!(error.kind(), NotFound | ConnectionRefused | ConnectionReset | BrokenPipe)
        }
        _ => false,
    }
}

/// Watches a Codex thread over either Desktop IPC or app-server (with 30 s reconnect backoff 250 ms to 2 s).
pub async fn watch_codex(
    target: &Target,
    thread_id: &str,
    on_state: StateCallback,
    on_disconnect: Rc<dyn Fn()>,
    env: Option<Env>,
) -> Result<Rc<dyn Fn()>, AppServerError> {
    if target.kind == "desktop" {
        return watch_desktop(&target.path, thread_id, on_state, on_disconnect).await.map_err(|e| match e {
            DeliveryError::Refused(r) => AppServerError::Refused(r),
            DeliveryError::Failed(io_err) => AppServerError::Io(io_err),
        });
    }

    struct WatchState {
        path: String,
        thread_id: String,
        env: Option<Env>,
        on_state: StateCallback,
        on_disconnect: Rc<dyn Fn()>,
        server: RefCell<Option<AppServer>>,
        stopped: Cell<bool>,
        ready: Cell<bool>,
        recovering: Cell<bool>,
    }

    impl WatchState {
        fn close(&self) {
            self.stopped.set(true);
            if let Some(srv) = self.server.borrow().as_ref() {
                srv.close();
            }
        }

        async fn attach(self: &Rc<Self>) -> Result<(), AppServerError> {
            let ws_recover = Rc::clone(self);
            let on_disc = Rc::new(move |err: AppServerError| {
                if ws_recover.ready.get() {
                    let w = Rc::clone(&ws_recover);
                    spawn_local(async move {
                        w.recover(err).await;
                    });
                }
            });
            let srv = AppServer::new(&self.path, Some(&self.thread_id), Some(on_disc), None, Platform::CURRENT)?;
            self.server.replace(Some(srv.clone()));
            srv.connect().await?;
            if self.stopped.get() {
                srv.close();
                return Err(AppServerError::Disconnected("App-server disconnected; delivery may be unknown".into()));
            }

            let ws_state = Rc::clone(self);
            let on_st: StateCallback = Rc::new(move |state: Runtime| {
                if !ws_state.stopped.get() {
                    (ws_state.on_state)(state)?;
                }
                Ok(())
            });
            let tid = self.thread_id.clone();
            let env_opt = self.env.clone();
            let wait_q: WaitForQuestion = Rc::new(move |questions, signal| {
                let tid = tid.clone();
                let env_opt = env_opt.clone();
                Box::pin(async move {
                    let active_env = env_opt.unwrap_or_else(current_env);
                    let rt = engine_runtime(&active_env, Platform::CURRENT);
                    wait_for_question(rt.as_ref(), "codex", &tid, questions, &signal).await
                })
            });
            let tid_a = self.thread_id.clone();
            let env_a = self.env.clone();
            let wait_a: WaitForApproval = Rc::new(move |approval, signal| {
                let tid = tid_a.clone();
                let env_opt = env_a.clone();
                Box::pin(async move {
                    let active_env = env_opt.unwrap_or_else(current_env);
                    let rt = engine_runtime(&active_env, Platform::CURRENT);
                    wait_for_decision(rt.as_ref(), "codex", &tid, approval, &signal, RETRY_DELAY).await
                })
            });
            srv.set_wait_for_approval(Some(wait_a));
            srv.observe(on_st, Some(wait_q)).await?;
            if self.stopped.get() {
                srv.close();
            }
            Ok(())
        }

        async fn recover(self: &Rc<Self>, mut error: AppServerError) {
            if self.stopped.get() || self.recovering.get() {
                return;
            }
            self.recovering.set(true);
            // If reporting `unknown` also fails (e.g. registry row or state database gone),
            // exit immediately with code 1 and leave receiver files intact so the next start replaces it.
            if (self.on_state)(Runtime::new("unknown", "unknown")).is_err() {
                exit(1);
            }
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut delay_ms = 250u64;
            while !self.stopped.get() && reconnectable(&error) && Instant::now() < deadline {
                sleep(Duration::from_millis(delay_ms)).await;
                if self.stopped.get() {
                    return;
                }
                match self.attach().await {
                    Ok(()) => {
                        self.recovering.set(false);
                        return;
                    }
                    Err(failure) => {
                        if let Some(srv) = self.server.borrow().as_ref() {
                            srv.close();
                        }
                        error = failure;
                        delay_ms = (delay_ms * 2).min(2_000);
                    }
                }
            }
            if !self.stopped.get() {
                self.close();
                (self.on_disconnect)();
            }
        }
    }

    let state = Rc::new(WatchState {
        path: target.path.clone(),
        thread_id: thread_id.to_owned(),
        env,
        on_state,
        on_disconnect,
        server: RefCell::new(None),
        stopped: Cell::new(false),
        ready: Cell::new(false),
        recovering: Cell::new(false),
    });

    if let Err(err) = state.attach().await {
        state.close();
        return Err(err);
    }
    state.ready.set(true);
    Ok(Rc::new(move || state.close()))
}

/// Reads the live runtime state from Desktop IPC or app-server.
pub async fn read_codex_runtime(target: &Target, thread_id: &str) -> io::Result<Runtime> {
    if target.kind == "desktop" {
        read_desktop_runtime(&target.path, thread_id).await.map_err(|e| io::Error::other(e.to_string()))
    } else {
        with_app_server(
            &target.path,
            thread_id,
            |server| async move { server.runtime().await },
            None,
            Platform::CURRENT,
        )
        .await
        .map_err(AppServerError::into_io)
    }
}

/// Reads the thread working directory from Desktop IPC or app-server.
pub async fn read_codex_cwd(target: &Target, thread_id: &str, timeout_ms: Option<u64>) -> io::Result<String> {
    if target.kind == "desktop" {
        read_desktop_cwd(&target.path, thread_id, timeout_ms).await.map_err(|e| io::Error::other(e.to_string()))
    } else {
        with_app_server(
            &target.path,
            thread_id,
            |server| async move { server.cwd().await },
            timeout_ms,
            Platform::CURRENT,
        )
        .await
        .map_err(AppServerError::into_io)
    }
}

/// Reads committed inputs from Desktop IPC or app-server.
pub async fn read_codex_inputs(
    target: &Target,
    thread_id: &str,
    awaiting: Vec<String>,
    timeout_ms: Option<u64>,
) -> io::Result<Inputs> {
    if target.kind == "desktop" {
        read_desktop_inputs(&target.path, thread_id, timeout_ms).await.map_err(|e| io::Error::other(e.to_string()))
    } else {
        with_app_server(
            &target.path,
            thread_id,
            move |server| async move { server.inputs(&awaiting).await },
            timeout_ms,
            Platform::CURRENT,
        )
        .await
        .map_err(AppServerError::into_io)
    }
}

/// Delivers one message to Desktop IPC or app-server.
pub async fn deliver_to_codex(
    target: &Target,
    thread_id: &str,
    input_id: &str,
    text: &str,
    phone: bool,
    timeout_ms: Option<u64>,
) -> Result<Delivered, DeliveryError> {
    if target.kind == "desktop" {
        deliver_to_desktop(&target.path, thread_id, input_id, text).await
    } else {
        let input_id = input_id.to_owned();
        let text = text.to_owned();
        with_app_server(
            &target.path,
            thread_id,
            move |server| async move { server.submit(&input_id, &text, phone).await },
            timeout_ms,
            Platform::CURRENT,
        )
        .await
        .map_err(AppServerError::into_delivery_error)
    }
}

/// Default Codex `Host` implementation backed by a target reader (reads `Bridge::target()` on each call).
pub struct CodexHost {
    thread_id: String,
    read_target: Rc<dyn Fn() -> io::Result<Target>>,
    request_timeout_ms: Option<u64>,
}

impl CodexHost {
    pub fn new(
        thread_id: impl Into<String>,
        read_target: Rc<dyn Fn() -> io::Result<Target>>,
        request_timeout_ms: Option<u64>,
    ) -> Rc<Self> {
        Rc::new(Self { thread_id: thread_id.into(), read_target, request_timeout_ms })
    }
}

impl Host for CodexHost {
    fn entrypoint(&self) -> &'static str {
        "codex-asb-bridge"
    }

    fn transport(&self) -> io::Result<String> {
        Ok((self.read_target)()?.kind)
    }

    fn remote_agent(&self) -> &'static str {
        "codex"
    }

    fn pid(&self) -> u32 {
        std::process::id()
    }

    fn receiver_error(&self) -> &'static str {
        CODEX_RECEIVER_ERROR
    }

    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
        let target = (self.read_target)();
        let tid = self.thread_id.clone();
        Box::pin(async move { read_codex_runtime(&target?, &tid).await })
    }

    fn inputs(&self, awaiting: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>> {
        let target = (self.read_target)();
        let tid = self.thread_id.clone();
        let timeout_ms = self.request_timeout_ms;
        Box::pin(async move { read_codex_inputs(&target?, &tid, awaiting, timeout_ms).await })
    }

    fn deliver(&self, delivery: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>> {
        let target = (self.read_target)();
        let tid = self.thread_id.clone();
        let timeout_ms = self.request_timeout_ms;
        Box::pin(async move {
            let target = target?;
            deliver_to_codex(
                &target,
                &tid,
                &delivery.input_id,
                &delivery.text.to_string_lossy(),
                delivery.phone,
                timeout_ms,
            )
            .await
        })
    }
}
