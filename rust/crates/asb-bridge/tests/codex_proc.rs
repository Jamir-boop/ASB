//! Real-process tests for `codex_hook` (`bridge/test/hook.test.ts`, `bridge/test/revive.test.ts`,
//! `bridge/test/app-server.test.ts` hook/revive test, Windows D-107 revive test, hook-killed-before-ready,
//! and cross-version tests against the 0.15.8 Bun bundle).
//!
//! Uses `harness = false` so `std::env::current_exe()` directly dispatches `codex-hook` (and later `codex-mcp`)
//! without any extra `[[bin]]` target or test-only override.

#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::fs;
use std::path::Path;
use std::time::Duration;

use asb_bridge::codex_hook::{
    CODEX_HOOK_COMMAND, CODEX_HOOK_REVIVE_FLAG, CODEX_MCP_COMMAND, HookPaths, STATE_RETENTION_MS, revive,
    run_codex_hook_cli,
};
use asb_bridge::codex_server::run_codex_mcp_cli;
use asb_core::js;
use asb_core::platform::{Env, Platform, Runtime};
use asb_core::process::random_uuid;
use asb_core::program::{exit, finish, start};
use rusqlite::Connection;
use tempfile::TempDir;
use tokio::task::LocalSet;

fn run_local<T>(work: impl std::future::Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let limit = Duration::from_secs(120);
    LocalSet::new().block_on(&runtime, async { tokio::time::timeout(limit, work).await.expect("test timed out") })
}

fn make_dir(path: &str) {
    fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn temp_dir(prefix: &str) -> TempDir {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

fn path_str(p: &Path) -> String {
    p.to_str().unwrap().to_owned()
}

fn test_env(pairs: &[(&str, &str)]) -> Env {
    let mut env = Env::new();
    for (k, v) in pairs {
        env.insert((*k).into(), (*v).into());
    }
    env
}

/// D-107 (cross-platform: runs on both Linux and Windows):
/// On Windows `revive` fails to reach the app-server with ECONNREFUSED without connecting to any port,
/// so it has no loaded list and deletes NO state files even when ended > 30 days ago.
fn test_windows_d107_revive_deletes_no_state_file() {
    run_local(async {
        let root = temp_dir("asb-win-revive-");
        let root_str = path_str(root.path());
        let state_dir = format!("{root_str}/plugin-state/asb-bridge");
        let app_dir = format!("{root_str}/app-server-control");
        let config_dir = format!("{root_str}/claude");
        make_dir(&state_dir);
        make_dir(&app_dir);
        make_dir(&config_dir);

        // Create a dummy socket file so check_socket_file succeeds and triggers D-107 ECONNREFUSED.
        fs::write(format!("{app_dir}/app-server-control.sock"), b"").unwrap();

        let old_id = random_uuid();
        let db_path = format!("{state_dir}/{old_id}.sqlite");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE transport (singleton INTEGER PRIMARY KEY, kind TEXT, path TEXT);
             CREATE TABLE lifecycle (singleton INTEGER PRIMARY KEY, generation TEXT, active INTEGER, ended_at INTEGER);",
        )
        .unwrap();
        db.execute("INSERT INTO transport VALUES (1, 'app-server', ?)", [format!("{app_dir}/app-server-control.sock")])
            .unwrap();
        let old_end = js::now_ms() - STATE_RETENTION_MS - 5 * 24 * 60 * 60 * 1000;
        db.execute("INSERT INTO lifecycle VALUES (1, ?, 0, ?)", rusqlite::params![random_uuid(), old_end]).unwrap();
        drop(db);
        fs::write(format!("{db_path}-wal"), b"").unwrap();
        fs::write(format!("{db_path}-shm"), b"").unwrap();

        let env = test_env(&[
            ("USERPROFILE", &root_str),
            ("HOME", &root_str),
            ("CODEX_HOME", &root_str),
            ("CLAUDE_CONFIG_DIR", &config_dir),
        ]);
        let code = revive(100, &env, Platform::Windows).await;
        assert_eq!(code, 0);
        // None of the three state files were deleted because loaded-thread list failed per D-107.
        assert!(Path::new(&db_path).exists());
        assert!(Path::new(&format!("{db_path}-wal")).exists());
        assert!(Path::new(&format!("{db_path}-shm")).exists());
    });
}

/// Verifies empty env vars remain empty strings and home directory is not queried when both are set.
fn test_hook_paths_preserve_empty_env_vars() {
    let env = test_env(&[("HOME", "/tmp/home"), ("CODEX_HOME", ""), ("CLAUDE_CONFIG_DIR", "")]);
    let paths = HookPaths::from_env(&env, Platform::Linux).unwrap();
    assert_eq!(paths.codex_home, "");
    assert_eq!(paths.config_dir, "");
    assert_eq!(paths.state_dir, asb_core::path::join(&["plugin-state", "asb-bridge"]));

    // With both CLAUDE_CONFIG_DIR and CODEX_HOME set, no HOME/USERPROFILE is required.
    let no_home = test_env(&[("CODEX_HOME", "/custom/codex"), ("CLAUDE_CONFIG_DIR", "/custom/claude")]);
    let paths2 = HookPaths::from_env(&no_home, Platform::Linux).unwrap();
    assert_eq!(paths2.codex_home, "/custom/codex");
    assert_eq!(paths2.config_dir, "/custom/claude");
    let paths3 = HookPaths::from_env(&no_home, Platform::Windows).unwrap();
    assert_eq!(paths3.codex_home, "/custom/codex");
    assert_eq!(paths3.config_dir, "/custom/claude");
}

#[cfg(unix)]
mod unix_tests {
    use super::*;

    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::io::{self, ErrorKind, Read, Write};
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Stdio;
    use std::rc::Rc;
    use std::time::Instant;

    use asb_bridge::bridge::Bridge;
    use asb_bridge::codex_hook::{CODEX_HOOK_RECEIVE_FLAG, socket_directory};
    use asb_bridge::host::Target;
    use asb_bridge::peer::{Frame, FrameKind, inbox, peers, socket_path};
    use asb_bridge::platform::{key_name, process_start};
    use asb_core::path::{dirname, join};
    use asb_core::process::pid_alive;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::process::Command;
    use tokio::sync::{mpsc, oneshot};
    use tokio::task::{JoinHandle, spawn_local};
    use tokio::time::sleep;
    use tungstenite::{
        Error as WsError, Message, WebSocket,
        protocol::{Role, WebSocketConfig},
    };

    async fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
        for _ in 0..1000 {
            if let Some(v) = check() {
                return v;
            }
            sleep(Duration::from_millis(5)).await;
        }
        panic!("condition not met in time");
    }

    fn kill_signal(pid: u32, sig: rustix::process::Signal) {
        if let Ok(raw) = i32::try_from(pid)
            && let Some(p) = rustix::process::Pid::from_raw(raw)
        {
            let _ = rustix::process::kill_process(p, sig);
        }
    }

    async fn stop_all_receivers(config_dir: &str) {
        let rows = peers(config_dir).unwrap_or_default();
        let pids: Vec<u32> = rows.iter().map(|p| p.pid).collect();
        for &pid in &pids {
            kill_signal(pid, rustix::process::Signal::CONT);
            kill_signal(pid, rustix::process::Signal::TERM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let live_rows = peers(config_dir).unwrap_or_default();
            if live_rows.is_empty() && pids.iter().all(|&p| !pid_alive(p)) {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        for &pid in &pids {
            kill_signal(pid, rustix::process::Signal::KILL);
        }
    }

    /// Runs our own Rust `codex-hook` subprocess via `current_exe()`.
    async fn run_rust_hook(
        env_pairs: &[(&str, &str)],
        extra_args: &[&str],
        stdin_json: Option<&Value>,
    ) -> (i32, String, String) {
        let exe = std::env::current_exe().unwrap();
        let mut cmd = Command::new(exe);
        cmd.arg(CODEX_HOOK_COMMAND).args(extra_args);
        for (k, v) in env_pairs {
            cmd.env(k, v);
        }
        cmd.stdin(if stdin_json.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        if let Some(payload) = stdin_json {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(js::stringify(payload).as_bytes()).await.unwrap();
            drop(stdin);
        }
        let out = child.wait_with_output().await.unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    // ---- Fake multi-thread Desktop IPC server (mirrors hook.test.ts & revive.test.ts) ----

    struct DesktopState {
        cwd: String,
        owned: Option<HashSet<String>>, // None = owns all threads
        pause_init: bool,
        stall_at: Option<String>,
        init_seen: Option<oneshot::Sender<()>>,
        release_init: Option<oneshot::Sender<()>>,
        requests: Vec<Value>,
        clients: Vec<mpsc::UnboundedSender<Option<Vec<u8>>>>,
    }

    struct FakeDesktop {
        path: String,
        thread_id: String,
        state: Rc<RefCell<DesktopState>>,
        accept: JoinHandle<()>,
    }

    impl FakeDesktop {
        async fn start(codex_home: &str, cwd: &str, owned: Option<HashSet<String>>) -> Self {
            let ipc_dir = format!("{codex_home}/ipc");
            make_dir(&ipc_dir);
            let path = format!("{ipc_dir}/ipc.sock");
            let listener = UnixListener::bind(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let thread_id = random_uuid();
            let state = Rc::new(RefCell::new(DesktopState {
                cwd: cwd.to_owned(),
                owned,
                pause_init: false,
                stall_at: None,
                init_seen: None,
                release_init: None,
                requests: Vec::new(),
                clients: Vec::new(),
            }));
            let st = Rc::clone(&state);
            let accept = spawn_local(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let st = Rc::clone(&st);
                    spawn_local(async move {
                        serve_desktop_conn(stream, st).await;
                    });
                }
            });
            Self { path, thread_id, state, accept }
        }

        fn disconnect_all(&self) {
            for tx in self.state.borrow_mut().clients.drain(..) {
                let _ = tx.send(None);
            }
        }

        fn send_status_patch(&self, status_type: &str) {
            let bytes = frame_bytes(&json!({
                "type": "broadcast",
                "method": "thread-stream-state-changed",
                "sourceClientId": "owner",
                "version": 11,
                "params": {
                    "conversationId": self.thread_id,
                    "change": {
                        "type": "patches",
                        "patches": [{ "path": ["threadRuntimeStatus"], "value": { "type": status_type } }]
                    }
                }
            }));
            self.state.borrow_mut().clients.retain(|tx| tx.send(Some(bytes.clone())).is_ok());
        }

        fn connections(&self) -> usize {
            self.state.borrow_mut().clients.retain(|tx| !tx.is_closed());
            self.state.borrow().clients.len()
        }

        fn close(self) {
            self.accept.abort();
            self.disconnect_all();
        }
    }

    fn frame_bytes(val: &Value) -> Vec<u8> {
        let body = js::stringify(val);
        let mut out = Vec::with_capacity(4 + body.len());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body.as_bytes());
        out
    }

    async fn serve_desktop_conn(stream: UnixStream, state: Rc<RefCell<DesktopState>>) {
        let (mut reader, mut writer) = stream.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Option<Vec<u8>>>();
        state.borrow_mut().clients.push(tx.clone());

        let write_task = spawn_local(async move {
            while let Some(item) = rx.recv().await {
                match item {
                    None => break,
                    Some(bytes) => {
                        if writer.write_all(&bytes).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let mut buf = Vec::<u8>::new();
        let mut tmp = [0u8; 4096];
        while let Ok(n) = reader.read(&mut tmp).await {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            while buf.len() >= 4 {
                let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
                if buf.len() < 4 + len {
                    break;
                }
                let body = buf[4..4 + len].to_vec();
                buf.drain(..4 + len);
                let Ok(req) = js::parse(&String::from_utf8_lossy(&body)) else { break };
                state.borrow_mut().requests.push(req.clone());
                let method = req["method"].as_str().unwrap_or("");
                if state.borrow().stall_at.as_deref() == Some(method) {
                    continue;
                }
                if method == "thread-stream-following-changed" {
                    if req["params"]["following"] != json!(true) {
                        continue;
                    }
                    let cid = req["params"]["conversationId"].as_str().unwrap_or("");
                    let cwd = state.borrow().cwd.clone();
                    let snap = json!({
                        "type": "broadcast", "sourceClientId": "owner", "method": "thread-stream-state-changed", "version": 11,
                        "params": { "conversationId": cid, "change": { "type": "snapshot",
                            "conversationState": { "cwd": cwd, "threadRuntimeStatus": { "type": "idle" },
                                "turns": [], "turnHistory": { "kind": "legacy" }, "currentPermissions": { "approvalPolicy": "on-request" } } } }
                    });
                    let _ = tx.send(Some(frame_bytes(&snap)));
                } else if method == "thread-owner-discovery" {
                    let cid = req["params"]["conversationId"].as_str().unwrap_or("");
                    let is_owned = state.borrow().owned.as_ref().is_none_or(|set| set.contains(cid));
                    let reply = if is_owned {
                        json!({
                            "type": "response", "requestId": req["requestId"], "handledByClientId": "owner",
                            "resultType": "success", "result": { "supportsUntrustedAppInput": true }
                        })
                    } else {
                        json!({
                            "type": "response", "requestId": req["requestId"],
                            "resultType": "error", "error": "no-client-found"
                        })
                    };
                    let _ = tx.send(Some(frame_bytes(&reply)));
                } else if method == "initialize" {
                    let reply = frame_bytes(&json!({
                        "type": "response", "requestId": req["requestId"], "handledByClientId": "owner",
                        "resultType": "success", "result": { "clientId": random_uuid() }
                    }));
                    let paused = state.borrow().pause_init;
                    if paused {
                        let (rel_tx, rel_rx) = oneshot::channel();
                        {
                            let mut st = state.borrow_mut();
                            st.release_init = Some(rel_tx);
                            if let Some(seen) = st.init_seen.take() {
                                let _ = seen.send(());
                            }
                        }
                        let tx_c = tx.clone();
                        spawn_local(async move {
                            if rel_rx.await.is_ok() {
                                let _ = tx_c.send(Some(reply));
                            }
                        });
                    } else {
                        let _ = tx.send(Some(reply));
                    }
                }
            }
        }
        write_task.abort();
        state.borrow_mut().clients.retain(|c| !c.same_channel(&tx));
    }

    // ---- Fake AppServer WebSocket server (mirrors app-server-fixture.ts) ----

    struct AsyncUnixIo {
        stream: UnixStream,
        want: tokio::io::Interest,
    }
    impl AsyncUnixIo {
        fn new(stream: UnixStream) -> Self {
            Self { stream, want: tokio::io::Interest::READABLE }
        }
    }
    impl Read for AsyncUnixIo {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.stream.try_read(buf) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.want = tokio::io::Interest::READABLE;
                    Err(e)
                }
                other => other,
            }
        }
    }
    impl Write for AsyncUnixIo {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.stream.try_write(buf) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.want = tokio::io::Interest::WRITABLE;
                    Err(e)
                }
                other => other,
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct AppState {
        cwd: String,
        thread_id: String,
        status: String,
        loaded: bool,
        fail_loaded_list: bool,
        requests: Vec<Value>,
        clients: Vec<mpsc::UnboundedSender<Option<String>>>,
    }

    struct FakeAppServer {
        path: String,
        thread_id: String,
        state: Rc<RefCell<AppState>>,
        accept: JoinHandle<()>,
    }

    impl FakeAppServer {
        async fn start(codex_home: &str, cwd: &str) -> Self {
            let dir = format!("{codex_home}/app-server-control");
            make_dir(&dir);
            let path = format!("{dir}/app-server-control.sock");
            let listener = UnixListener::bind(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let thread_id = random_uuid();
            let state = Rc::new(RefCell::new(AppState {
                cwd: cwd.to_owned(),
                thread_id: thread_id.clone(),
                status: "idle".into(),
                loaded: true,
                fail_loaded_list: false,
                requests: Vec::new(),
                clients: Vec::new(),
            }));
            let st = Rc::clone(&state);
            let accept = spawn_local(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let st = Rc::clone(&st);
                    spawn_local(async move {
                        serve_app_conn(stream, st).await;
                    });
                }
            });
            Self { path, thread_id, state, accept }
        }

        fn set_status(&self, status_type: &str) {
            self.state.borrow_mut().status = status_type.to_owned();
            let msg = js::stringify(&json!({
                "method": "thread/status/changed",
                "params": { "threadId": self.thread_id, "status": { "type": status_type } }
            }));
            self.state.borrow_mut().clients.retain(|tx| tx.send(Some(msg.clone())).is_ok());
        }

        fn close(self) {
            self.accept.abort();
            for tx in self.state.borrow_mut().clients.drain(..) {
                let _ = tx.send(None);
            }
        }
    }

    async fn serve_app_conn(mut stream: UnixStream, state: Rc<RefCell<AppState>>) {
        use base64::Engine as _;
        use sha1::{Digest as _, Sha1};
        let cfg = WebSocketConfig::default()
            .max_message_size(Some(256 * 1024 * 1024))
            .max_frame_size(Some(256 * 1024 * 1024));
        let mut data = Vec::with_capacity(512);
        let mut chunk = [0u8; 4096];
        let sep = loop {
            if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            let Ok(n) = stream.read(&mut chunk).await else { return };
            if n == 0 {
                return;
            }
            data.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&data[..sep]);
        let Some(key) = head.split("\r\n").find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("sec-websocket-key").then(|| v.trim().to_owned())
        }) else {
            return;
        };
        let mut sha = Sha1::new();
        sha.update(key.as_bytes());
        sha.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        let accept = base64::engine::general_purpose::STANDARD.encode(sha.finalize());
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        if stream.write_all(resp.as_bytes()).await.is_err() {
            return;
        }
        let rest = data.split_off(sep + 4);
        let mut ws: WebSocket<AsyncUnixIo> =
            WebSocket::from_partially_read(AsyncUnixIo::new(stream), rest, Role::Server, Some(cfg));
        let (tx, mut rx) = mpsc::unbounded_channel::<Option<String>>();
        state.borrow_mut().clients.push(tx.clone());
        let mut need_flush = false;
        loop {
            tokio::select! {
                biased;
                item = rx.recv(), if !need_flush => {
                    match item {
                        None | Some(None) => return,
                        Some(Some(txt)) => {
                            let _ = ws.write(Message::text(txt));
                            match ws.flush() {
                                Ok(()) => need_flush = false,
                                Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => need_flush = true,
                                Err(_) => return,
                            }
                        }
                    }
                }
                w = ws.get_ref().stream.writable(), if need_flush => {
                    if w.is_err() { return; }
                    match ws.flush() {
                        Ok(()) => need_flush = false,
                        Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(_) => return,
                    }
                }
                r = ws.get_ref().stream.readable() => {
                    if r.is_err() { return; }
                    loop {
                        match ws.read() {
                            Ok(Message::Text(txt)) => {
                                let Ok(pkt) = js::parse(txt.as_str()) else { return };
                                state.borrow_mut().requests.push(pkt.clone());
                                let Some(method) = pkt["method"].as_str() else { continue };
                                let id = pkt.get("id").cloned();
                                let send = |v: Value| { let _ = tx.send(Some(js::stringify(&v))); };
                                match method {
                                    "initialize" => send(json!({ "id": id, "result": { "serverInfo": { "name": "fake" } } })),
                                    "initialized" => {}
                                    "thread/loaded/list" => {
                                        let st = state.borrow();
                                        if st.fail_loaded_list {
                                            send(json!({ "id": id, "error": { "code": -32000, "message": "Loaded list unavailable" } }));
                                        } else {
                                            let data = if st.loaded { json!([st.thread_id]) } else { json!([]) };
                                            send(json!({ "id": id, "result": { "data": data, "nextCursor": null } }));
                                        }
                                    }
                                    "thread/read" => {
                                        let st = state.borrow();
                                        let req_tid = pkt["params"]["threadId"].as_str().unwrap_or("");
                                        let status = if st.loaded && req_tid == st.thread_id {
                                            st.status.as_str()
                                        } else {
                                            "notLoaded"
                                        };
                                        send(json!({ "id": id, "result": { "thread": {
                                            "id": req_tid, "cwd": st.cwd, "status": { "type": status }, "canAcceptDirectInput": true
                                        } } }));
                                    }
                                    "thread/queue/list" => send(json!({ "id": id, "result": { "data": [] } })),
                                    "thread/resume" => {
                                        let st = state.borrow();
                                        let req_tid = pkt["params"]["threadId"].as_str().unwrap_or("");
                                        let status = if st.loaded && req_tid == st.thread_id { "idle" } else { "notLoaded" };
                                        send(json!({ "id": id, "result": {
                                            "thread": { "id": req_tid, "cwd": st.cwd, "status": { "type": status }, "canAcceptDirectInput": true },
                                            "approvalPolicy": "on-request", "sandbox": { "type": "workspaceWrite" }
                                        } }));
                                    }
                                    _ => send(json!({ "id": id, "error": { "code": -32601, "message": "unknown" } })),
                                }
                            }
                            Ok(Message::Close(_)) => return,
                            Ok(_) => {}
                            Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => break,
                            Err(_) => return,
                        }
                    }
                }
            }
        }
    }

    fn previous_receiver(codex_home: &str, thread_id: &str, target: &Target, ended_at: Option<Value>) {
        let state_dir = format!("{codex_home}/plugin-state/asb-bridge");
        make_dir(&state_dir);
        let db = Connection::open(format!("{state_dir}/{thread_id}.sqlite")).unwrap();
        let col = if ended_at.is_some() { ", ended_at INTEGER" } else { "" };
        db.execute_batch(&format!(
            "CREATE TABLE transport (singleton INTEGER PRIMARY KEY, kind TEXT, path TEXT);
             CREATE TABLE lifecycle (singleton INTEGER PRIMARY KEY, generation TEXT, active INTEGER{col});"
        ))
        .unwrap();
        db.execute("INSERT INTO transport VALUES (1, ?, ?)", [&target.kind, &target.path]).unwrap();
        match ended_at {
            None => {
                db.execute("INSERT INTO lifecycle VALUES (1, ?, 0)", [random_uuid()]).unwrap();
            }
            Some(v) => {
                if let Some(n) = v.as_i64() {
                    db.execute("INSERT INTO lifecycle VALUES (1, ?, 0, ?)", rusqlite::params![random_uuid(), n])
                        .unwrap();
                } else if let Some(f) = v.as_f64() {
                    db.execute("INSERT INTO lifecycle VALUES (1, ?, 0, ?)", rusqlite::params![random_uuid(), f])
                        .unwrap();
                } else {
                    db.execute("INSERT INTO lifecycle VALUES (1, ?, 0, NULL)", [random_uuid()]).unwrap();
                }
            }
        }
    }

    fn ended_state(codex_home: &str, thread_id: &str, target: &Target, days_ago: Option<i64>) -> Vec<String> {
        let ended = days_ago.map(|d| json!(js::now_ms() - d * 24 * 60 * 60 * 1000));
        previous_receiver(codex_home, thread_id, target, ended);
        let base = format!("{codex_home}/plugin-state/asb-bridge/{thread_id}.sqlite");
        fs::write(format!("{base}-wal"), b"").unwrap();
        fs::write(format!("{base}-shm"), b"").unwrap();
        vec![base.clone(), format!("{base}-wal"), format!("{base}-shm")]
    }

    fn exists_triplet(paths: &[String]) -> [bool; 3] {
        [Path::new(&paths[0]).exists(), Path::new(&paths[1]).exists(), Path::new(&paths[2]).exists()]
    }

    struct StaleHolder {
        child: tokio::process::Child,
        pid: u32,
        row: String,
        key: String,
        _inbox: asb_bridge::peer::Inbox,
    }

    impl StaleHolder {
        async fn start(config_dir: &str, folder: &str, thread_id: &str, proc_start: Option<&str>) -> Self {
            make_dir(&format!("{config_dir}/sessions"));
            make_dir(folder);
            let child =
                Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
            let pid = child.id().unwrap();
            let box_ = inbox(folder, |_| Ok(()), Some(&format!("{pid}.sock")), None).unwrap();
            let sock = socket_path(&box_.address).unwrap();
            let key = format!("{config_dir}/sessions/{}", key_name(pid, &sock));
            let mut key_doc = json!({ "token": "t".repeat(64) });
            if let Some(ps) = proc_start {
                key_doc["procStart"] = json!(ps);
            }
            fs::write(&key, js::stringify(&key_doc)).unwrap();
            fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
            let row = format!("{config_dir}/sessions/{pid}.json");
            let mut rec = json!({
                "pid": pid, "sessionId": thread_id, "messagingSocketPath": sock,
                "cwd": "/tmp", "peerProtocol": 1, "entrypoint": "codex-asb-bridge"
            });
            if let Some(ps) = proc_start {
                rec["procStart"] = json!(ps);
            }
            fs::write(&row, js::stringify(&rec)).unwrap();
            fs::set_permissions(&row, fs::Permissions::from_mode(0o600)).unwrap();
            Self { child, pid, row, key, _inbox: box_ }
        }

        async fn close(mut self) {
            let _ = self._inbox.close().await;
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
        }
    }

    // ---- Ported hook.test.ts tests ----

    pub fn test_hook_lifecycle_resume_sigkill_disconnect_and_race() {
        run_local(async {
            let root = temp_dir("uds-life-");
            let root_str = path_str(root.path());
            let codex_home = format!("{root_str}/codex");
            let config_dir = format!("{root_str}/claude");
            make_dir(&format!("{root_str}/cc-socks"));
            // Deliberately 0755 so hook rejects it and falls back to /tmp/cc-socks-<uid>.
            fs::set_permissions(format!("{root_str}/cc-socks"), fs::Permissions::from_mode(0o755)).unwrap();

            let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
            let thread_id = random_uuid();
            let other_id = random_uuid();
            let env_pairs = [
                ("CODEX_HOME", codex_home.as_str()),
                ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                ("XDG_RUNTIME_DIR", root_str.as_str()),
                ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
            ];
            let live_of = |id: &str| {
                peers(&config_dir).unwrap_or_default().into_iter().filter(|p| p.session_id == id).collect::<Vec<_>>()
            };

            let (c, o, e) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": thread_id, "cwd": root_str, "hook_event_name": "SessionStart" })),
            )
            .await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            let first = live_of(&thread_id).pop().expect("first receiver");
            assert_eq!(first.cwd.to_string_lossy(), root_str);
            let uid = rustix::process::getuid().as_raw();
            assert!(first.messaging_socket_path.starts_with(&format!("/tmp/cc-socks-{uid}/")));

            // Idempotent second SessionStart keeps same PID.
            let (c, o, e) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": thread_id, "cwd": root_str, "hook_event_name": "SessionStart" })),
            )
            .await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            let second = live_of(&thread_id);
            assert_eq!(second.len(), 1);
            assert_eq!(second[0].pid, first.pid);

            // Second independent thread.
            let (c, o, e) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": other_id, "cwd": root_str, "hook_event_name": "SessionStart" })),
            )
            .await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            assert_eq!(live_of(&other_id).len(), 1);

            // SessionEnd removes thread_id and leaves other_id.
            let (c, o, e) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": thread_id, "cwd": root_str, "hook_event_name": "SessionEnd" })),
            )
            .await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            assert!(live_of(&thread_id).is_empty());
            assert!(!Path::new(&first.messaging_socket_path).exists());
            assert_eq!(live_of(&other_id).len(), 1);

            // SIGKILL receiver then SessionStart resumes with a new PID.
            let (c, o, e) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": thread_id, "cwd": root_str, "hook_event_name": "SessionStart" })),
            )
            .await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            let crashed = live_of(&thread_id).pop().unwrap();
            kill_signal(crashed.pid, rustix::process::Signal::KILL);
            until(|| live_of(&thread_id).is_empty().then_some(())).await;

            let (c, o, e) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": thread_id, "cwd": root_str, "hook_event_name": "SessionStart" })),
            )
            .await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            let resumed = live_of(&thread_id).pop().unwrap();
            assert_ne!(resumed.pid, crashed.pid);

            // Desktop disconnect cleans up all receivers and socket files.
            desktop.disconnect_all();
            until(|| peers(&config_dir).unwrap_or_default().is_empty().then_some(())).await;
            assert!(!Path::new(&resumed.messaging_socket_path).exists());

            // Racing SessionStart + SessionEnd while initialize handshake is paused.
            let (seen_tx, seen_rx) = oneshot::channel();
            {
                let mut st = desktop.state.borrow_mut();
                st.pause_init = true;
                st.init_seen = Some(seen_tx);
            }
            let racing_id = random_uuid();
            let env_owned: Vec<(String, String)> = env_pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
            let root_c = root_str.clone();
            let race_c = racing_id.clone();
            let opening = spawn_local(async move {
                let refs: Vec<(&str, &str)> = env_owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                run_rust_hook(
                    &refs,
                    &[],
                    Some(&json!({ "session_id": race_c, "cwd": root_c, "hook_event_name": "SessionStart" })),
                )
                .await
            });
            seen_rx.await.unwrap();
            let (c, o, e) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": racing_id, "cwd": root_str, "hook_event_name": "SessionEnd" })),
            )
            .await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            let rel = desktop.state.borrow_mut().release_init.take().unwrap();
            let _ = rel.send(());
            let (rc, _ro, re) = opening.await.unwrap();
            assert_eq!(rc, 1);
            assert!(re.contains("Session ended or was replaced"), "stderr was: {re}");
            assert!(live_of(&racing_id).is_empty());

            stop_all_receivers(&config_dir).await;
            desktop.close();
        });
    }

    pub fn test_hook_killed_before_ready_leaves_no_process_and_no_file() {
        run_local(async {
            let root = temp_dir("uds-kill-hook-");
            let root_str = path_str(root.path());
            let codex_home = format!("{root_str}/codex");
            let config_dir = format!("{root_str}/claude");
            make_dir(&config_dir);
            let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
            let (seen_tx, seen_rx) = oneshot::channel();
            {
                let mut st = desktop.state.borrow_mut();
                st.pause_init = true;
                st.init_seen = Some(seen_tx);
            }
            let thread_id = random_uuid();
            let exe = std::env::current_exe().unwrap();
            let mut cmd = Command::new(exe);
            cmd.arg(CODEX_HOOK_COMMAND)
                .env("CODEX_HOME", &codex_home)
                .env("CLAUDE_CONFIG_DIR", &config_dir)
                .env("XDG_RUNTIME_DIR", &root_str)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut hook_child = cmd.spawn().unwrap();
            {
                let mut stdin = hook_child.stdin.take().unwrap();
                stdin
                    .write_all(
                        js::stringify(
                            &json!({ "session_id": thread_id, "cwd": root_str, "hook_event_name": "SessionStart" }),
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
            // Wait until detached receiver reaches Desktop initialize, then SIGKILL the hook BEFORE ready!
            seen_rx.await.unwrap();
            let _ = hook_child.kill().await;
            let _ = hook_child.wait().await;
            // Release initialize: receiver sees stdin EOF before ready -> closes itself with 0 leftover processes/files!
            let rel = desktop.state.borrow_mut().release_init.take().unwrap();
            let _ = rel.send(());
            until(|| (desktop.connections() == 0).then_some(())).await;
            sleep(Duration::from_millis(40)).await;
            assert!(peers(&config_dir).unwrap_or_default().is_empty());
            desktop.close();
        });
    }

    pub fn test_session_end_running_and_stopped_sends_one_exited_and_one_expired_notice() {
        run_local(async {
            for stopped in [false, true] {
                let root = temp_dir("uds-end-");
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                make_dir(&format!("{config_dir}/sessions"));
                let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
                let thread_id = desktop.thread_id.clone();
                let env_pairs = [
                    ("CODEX_HOME", codex_home.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                    ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
                ];

                // Two peer agents with real inboxes: held + waiting.
                let mut agents = Vec::new();
                for name in ["held", "waiting"] {
                    let folder = format!("{root_str}/{name}");
                    make_dir(&folder);
                    let child = Command::new("cat")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .unwrap();
                    let pid = child.id().unwrap();
                    let frames: Rc<RefCell<Vec<Frame>>> = Rc::new(RefCell::new(Vec::new()));
                    let f_c = Rc::clone(&frames);
                    let box_ = inbox(
                        &folder,
                        move |f| {
                            f_c.borrow_mut().push(f);
                            Ok(())
                        },
                        Some(&format!("{pid}.sock")),
                        None,
                    )
                    .unwrap();
                    let ps = process_start(pid).await.unwrap();
                    let row_path = format!("{config_dir}/sessions/{pid}.json");
                    fs::write(
                        &row_path,
                        js::stringify(&json!({
                            "pid": pid, "sessionId": random_uuid(), "messagingSocketPath": socket_path(&box_.address).unwrap(),
                            "cwd": "/tmp", "peerProtocol": 1, "peerFeatures": ["notify_idle"], "procStart": ps
                        })),
                    )
                    .unwrap();
                    fs::set_permissions(&row_path, fs::Permissions::from_mode(0o600)).unwrap();
                    agents.push((frames, box_, child));
                }

                let (c, o, e) = run_rust_hook(
                    &env_pairs,
                    &[],
                    Some(&json!({ "session_id": thread_id, "cwd": root_str, "hook_event_name": "SessionStart" })),
                )
                .await;
                assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));

                let db = Connection::open(format!("{codex_home}/plugin-state/asb-bridge/{thread_id}.sqlite")).unwrap();
                db.execute("UPDATE inbound_policy SET policy='hold' WHERE singleton=1", []).unwrap();

                let recv_sock = peers(&config_dir).unwrap().into_iter().find(|p| p.session_id == thread_id).unwrap();
                let transmit = |from: &str, mut frame: Value| {
                    let path = recv_sock.messaging_socket_path.clone();
                    frame["msgV"] = json!(1);
                    frame["from"] = json!(from);
                    async move {
                        let mut s = UnixStream::connect(&path).await.unwrap();
                        s.write_all((js::stringify(&frame) + "\n").as_bytes()).await.unwrap();
                        s.shutdown().await.unwrap();
                    }
                };

                let msg_id = random_uuid();
                transmit(
                    &agents[0].1.address,
                    json!({
                        "type": "user", "msg_id": msg_id, "session_id": thread_id,
                        "message": { "role": "user", "content": "<cross-session-message from-mode=\"prompting\">hello</cross-session-message>" }
                    }),
                )
                .await;
                until(|| {
                    db.query_row("SELECT 1 FROM messages WHERE id=? AND status='held'", [&msg_id], |_| Ok(())).ok()
                })
                .await;

                let sub_id = random_uuid();
                transmit(
                    &agents[1].1.address,
                    json!({ "type": "control", "action": "notify_when_idle", "msg_id": sub_id, "from_mode": "prompting" }),
                )
                .await;
                until(|| {
                    db.query_row("SELECT 1 FROM idle_requests WHERE id=? AND status='waiting'", [&sub_id], |_| Ok(()))
                        .ok()
                })
                .await;
                drop(db);

                if stopped {
                    kill_signal(recv_sock.pid, rustix::process::Signal::STOP);
                    let (c, _o, e) = run_rust_hook(
                        &env_pairs,
                        &[],
                        Some(&json!({ "session_id": thread_id, "cwd": root_str, "hook_event_name": "SessionEnd" })),
                    )
                    .await;
                    assert_eq!((c, e.as_str()), (1, "Receiver did not stop\n"));
                    until(|| {
                        let idle_n = agents[1].0.borrow().iter().filter(|f| f.kind == FrameKind::IdleNotice).count();
                        let stat_n = agents[0].0.borrow().iter().filter(|f| f.kind == FrameKind::MessageStatus).count();
                        (idle_n == 1 && stat_n == 2).then_some(())
                    })
                    .await;
                    kill_signal(recv_sock.pid, rustix::process::Signal::CONT);
                    until(|| {
                        (!peers(&config_dir).unwrap_or_default().iter().any(|p| p.session_id == thread_id))
                            .then_some(())
                    })
                    .await;
                } else {
                    let (c, o, e) = run_rust_hook(
                        &env_pairs,
                        &[],
                        Some(&json!({ "session_id": thread_id, "cwd": root_str, "hook_event_name": "SessionEnd" })),
                    )
                    .await;
                    assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
                }

                sleep(Duration::from_millis(120)).await;
                let waiting_idle: Vec<_> =
                    agents[1].0.borrow().iter().filter(|f| f.kind == FrameKind::IdleNotice).cloned().collect();
                assert_eq!(waiting_idle.len(), 1);
                assert_eq!(waiting_idle[0].text("orig_msg_id").as_deref(), Some(sub_id.as_str()));
                assert_eq!(waiting_idle[0].text("state").as_deref(), Some("exited"));

                let held_statuses: Vec<_> = agents[0]
                    .0
                    .borrow()
                    .iter()
                    .filter(|f| f.kind == FrameKind::MessageStatus)
                    .map(|f| (f.text("orig_msg_id").unwrap(), f.text("status").unwrap()))
                    .collect();
                assert_eq!(held_statuses, vec![(msg_id.clone(), "held".into()), (msg_id, "expired".into())]);
                assert!(agents[0].0.borrow().iter().all(|f| f.kind != FrameKind::IdleNotice));
                assert!(agents[1].0.borrow().iter().all(|f| f.kind != FrameKind::MessageStatus));

                stop_all_receivers(&config_dir).await;
                for (_, box_, mut child) in agents {
                    let _ = box_.close().await;
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                desktop.close();
            }
        });
    }

    pub fn test_socket_directory_folder_selection_and_long_path_fallback() {
        run_local(async {
            for (rows, expected_rel) in [
                (vec![("relay", Some("asb-relay")), ("other", Some("codex-asb-bridge"))], "cc-socks"),
                (vec![("relay", Some("asb-relay")), ("claude-socks", None)], "claude-socks"),
            ] {
                let root = temp_dir("uds-folder-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                make_dir(&format!("{config_dir}/sessions"));
                let desktop = FakeDesktop::start(&root_str, &root_str, None).await;
                let mut holders = Vec::new();
                for (folder, entrypoint) in rows {
                    let full = format!("{root_str}/{folder}");
                    make_dir(&full);
                    let child = Command::new("cat")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .unwrap();
                    let pid = child.id().unwrap();
                    let box_ = inbox(&full, |_| Ok(()), Some(&format!("{pid}.sock")), None).unwrap();
                    let ps = process_start(pid).await.unwrap();
                    let mut rec = json!({
                        "pid": pid, "sessionId": random_uuid(), "messagingSocketPath": socket_path(&box_.address).unwrap(),
                        "cwd": "/tmp", "peerProtocol": 1, "procStart": ps
                    });
                    if let Some(ep) = entrypoint {
                        rec["entrypoint"] = json!(ep);
                    }
                    let row_path = format!("{config_dir}/sessions/{pid}.json");
                    fs::write(&row_path, js::stringify(&rec)).unwrap();
                    fs::set_permissions(&row_path, fs::Permissions::from_mode(0o600)).unwrap();
                    holders.push((box_, child));
                }
                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                    ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
                ];
                let (c, o, e) = run_rust_hook(
                    &env_pairs,
                    &[],
                    Some(
                        &json!({ "session_id": desktop.thread_id, "cwd": root_str, "hook_event_name": "SessionStart" }),
                    ),
                )
                .await;
                assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
                let recv = peers(&config_dir).unwrap().into_iter().find(|p| p.session_id == desktop.thread_id).unwrap();
                let rel = Path::new(dirname(&recv.messaging_socket_path))
                    .strip_prefix(root.path())
                    .unwrap()
                    .to_str()
                    .unwrap();
                assert_eq!(rel, expected_rel);

                stop_all_receivers(&config_dir).await;
                for (box_, mut child) in holders {
                    let _ = box_.close().await;
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                desktop.close();
            }

            // Path > 103 bytes falls back to /tmp/cc-socks-<uid>.
            let root = temp_dir("uds-long-");
            let long_dir = format!("{}/{}", path_str(root.path()), "a".repeat(95));
            let cfg = format!("{}/claude", path_str(root.path()));
            make_dir(&cfg);
            let env = test_env(&[("XDG_RUNTIME_DIR", &long_dir)]);
            let chosen = socket_directory(&cfg, &env, Platform::Linux).unwrap();
            let uid = rustix::process::getuid().as_raw();
            assert_eq!(chosen, format!("/tmp/cc-socks-{uid}"));
        });
    }

    pub fn test_session_start_over_stale_receiver_row() {
        run_local(async {
            // 1. With recorded procStart -> removes stale row & key, starts new receiver, never signals unrelated PID.
            {
                let root = temp_dir("uds-stale-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let state_dir = format!("{root_str}/plugin-state/asb-bridge");
                let desktop = FakeDesktop::start(&root_str, &root_str, None).await;
                let stale = StaleHolder::start(
                    &config_dir,
                    &format!("{root_str}/old"),
                    &desktop.thread_id,
                    Some("a previous process with this PID"),
                )
                .await;
                let b =
                    Bridge::open_codex(&desktop.thread_id, &config_dir, &state_dir, &desktop.path, None, None).unwrap();
                b.close().await.unwrap();
                let seed = Connection::open(format!("{state_dir}/{}.sqlite", desktop.thread_id)).unwrap();
                seed.execute(
                    "INSERT INTO receiver VALUES (1, ?, ?)",
                    rusqlite::params![stale.pid, "a previous process with this PID"],
                )
                .unwrap();
                drop(seed);

                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                    ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
                ];
                let (c, o, e) = run_rust_hook(
                    &env_pairs,
                    &[],
                    Some(
                        &json!({ "session_id": desktop.thread_id, "cwd": root_str, "hook_event_name": "SessionStart" }),
                    ),
                )
                .await;
                assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
                let rows: Vec<u32> = peers(&config_dir)
                    .unwrap()
                    .into_iter()
                    .filter(|p| {
                        p.session_id == desktop.thread_id && p.entrypoint.as_deref() == Some("codex-asb-bridge")
                    })
                    .map(|p| p.pid)
                    .collect();
                assert_eq!(rows.len(), 1);
                assert_ne!(rows[0], stale.pid);
                assert!(!Path::new(&stale.row).exists());
                assert!(!Path::new(&stale.key).exists());
                assert!(pid_alive(stale.pid));
                let after = Connection::open(format!("{state_dir}/{}.sqlite", desktop.thread_id)).unwrap();
                let db_pid: u32 =
                    after.query_row("SELECT pid FROM receiver WHERE singleton=1", [], |r| r.get(0)).unwrap();
                assert_eq!(db_pid, rows[0]);
                drop(after);

                for pid in rows {
                    kill_signal(pid, rustix::process::Signal::TERM);
                }
                until(|| peers(&config_dir).unwrap_or_default().is_empty().then_some(())).await;
                stale.close().await;
                desktop.close();
            }

            // 2. Without procStart -> fails with "Receiver process identity changed", keeps row, key, process.
            {
                let root = temp_dir("uds-stale-nops-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let desktop = FakeDesktop::start(&root_str, &root_str, None).await;
                let stale = StaleHolder::start(&config_dir, &format!("{root_str}/old"), &desktop.thread_id, None).await;
                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                    ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
                ];
                let (c, _o, e) = run_rust_hook(
                    &env_pairs,
                    &[],
                    Some(
                        &json!({ "session_id": desktop.thread_id, "cwd": root_str, "hook_event_name": "SessionStart" }),
                    ),
                )
                .await;
                assert_ne!(c, 0);
                assert!(e.contains("Receiver process identity changed"), "stderr: {e}");
                assert!(Path::new(&stale.row).exists());
                assert!(Path::new(&stale.key).exists());
                assert!(pid_alive(stale.pid));
                stale.close().await;
                desktop.close();
            }
        });
    }

    // ---- Ported app-server.test.ts hook/revive test ----

    pub fn test_cli_app_server_session_registers_withdraws_and_revives() {
        run_local(async {
            let root = temp_dir("asb-cli-app-");
            let root_str = path_str(root.path());
            let config_dir = format!("{root_str}/claude");
            let srv = FakeAppServer::start(&root_str, &root_str).await;
            let env_pairs = [
                ("CODEX_HOME", root_str.as_str()),
                ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                ("XDG_RUNTIME_DIR", root_str.as_str()),
            ];
            let (c, o, e) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": srv.thread_id, "cwd": root_str, "hook_event_name": "SessionStart" })),
            )
            .await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            assert_eq!(
                peers(&config_dir).unwrap().iter().map(|p| p.session_id.as_str()).collect::<Vec<_>>(),
                vec![srv.thread_id.as_str()]
            );

            let (c, o, e) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": srv.thread_id, "cwd": root_str, "hook_event_name": "SessionEnd" })),
            )
            .await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            assert!(peers(&config_dir).unwrap().is_empty());

            let (c, o, e) = run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await;
            assert_eq!((c, o.as_str(), e.as_str()), (0, "", ""));
            let revived: Vec<_> =
                peers(&config_dir).unwrap().into_iter().map(|p| (p.session_id, p.cwd.to_string_lossy())).collect();
            assert_eq!(revived, vec![(srv.thread_id.clone(), root_str.clone())]);

            stop_all_receivers(&config_dir).await;
            srv.close();
        });
    }

    // ---- Ported revive.test.ts tests ----

    pub fn test_revive_restart_and_concurrent_starters() {
        run_local(async {
            let root = temp_dir("uds-revive-");
            let root_str = path_str(root.path());
            let codex_home = format!("{root_str}/codex");
            let config_dir = format!("{root_str}/claude");
            let state_dir = format!("{codex_home}/plugin-state/asb-bridge");

            let registered = random_uuid();
            let never_started = random_uuid();
            let unowned = random_uuid();
            let owned = HashSet::from([registered.clone(), never_started.clone(), unowned.clone()]);
            let desktop = FakeDesktop::start(&codex_home, &root_str, Some(owned)).await;
            let env_pairs = [
                ("CODEX_HOME", codex_home.as_str()),
                ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                ("XDG_RUNTIME_DIR", root_str.as_str()),
                ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
            ];

            for id in [&registered, &unowned] {
                assert_eq!(
                    run_rust_hook(
                        &env_pairs,
                        &[],
                        Some(&json!({ "session_id": id, "cwd": root_str, "hook_event_name": "SessionStart" }))
                    )
                    .await,
                    (0, String::new(), String::new())
                );
                assert_eq!(
                    run_rust_hook(
                        &env_pairs,
                        &[],
                        Some(&json!({ "session_id": id, "cwd": root_str, "hook_event_name": "SessionEnd" }))
                    )
                    .await,
                    (0, String::new(), String::new())
                );
            }
            // Lifecycle row without transport row: never started.
            let st = Bridge::open_codex(&never_started, &config_dir, &state_dir, &desktop.path, None, None).unwrap();
            st.begin_session(None).unwrap();
            st.end_session().unwrap();
            st.close().await.unwrap();
            desktop.state.borrow_mut().owned.as_mut().unwrap().remove(&unowned);

            assert_eq!(
                run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await,
                (0, String::new(), String::new())
            );
            let live: Vec<_> = peers(&config_dir).unwrap();
            assert_eq!(live.len(), 1);
            assert_eq!(live[0].session_id, registered);
            let first_pid = live[0].pid;

            // Live receiver left alone on second revive.
            assert_eq!(
                run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await,
                (0, String::new(), String::new())
            );
            assert_eq!(peers(&config_dir).unwrap()[0].pid, first_pid);

            // 3 rounds of concurrent [revive, revive] and [revive, SessionStart].
            for _ in 0..3 {
                assert_eq!(
                    run_rust_hook(
                        &env_pairs,
                        &[],
                        Some(&json!({ "session_id": registered, "cwd": root_str, "hook_event_name": "SessionEnd" }))
                    )
                    .await,
                    (0, String::new(), String::new())
                );
                let (r1, r2) = tokio::join!(
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None),
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None),
                );
                assert_eq!((r1, r2), ((0, String::new(), String::new()), (0, String::new(), String::new())));
                assert_eq!(peers(&config_dir).unwrap().len(), 1);

                assert_eq!(
                    run_rust_hook(
                        &env_pairs,
                        &[],
                        Some(&json!({ "session_id": registered, "cwd": root_str, "hook_event_name": "SessionEnd" }))
                    )
                    .await,
                    (0, String::new(), String::new())
                );
                let start_reg = json!({ "session_id": registered, "cwd": root_str, "hook_event_name": "SessionStart" });
                let (r1, r2) = tokio::join!(
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None),
                    run_rust_hook(&env_pairs, &[], Some(&start_reg)),
                );
                assert_eq!((r1, r2), ((0, String::new(), String::new()), (0, String::new(), String::new())));
                assert_eq!(peers(&config_dir).unwrap().len(), 1);
            }

            stop_all_receivers(&config_dir).await;
            desktop.close();
        });
    }

    pub fn test_revive_loaded_list_mixed_pruning_burst_and_stalled_probes() {
        run_local(async {
            // 1. One loaded-thread query revives one old-schema receiver without probing 50 earlier unloaded threads.
            {
                let root = temp_dir("rv-app-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let srv = FakeAppServer::start(&root_str, &root_str).await;
                let target = Target::app_server(&srv.path);
                previous_receiver(&root_str, &srv.thread_id, &target, None);
                for _ in 0..50 {
                    previous_receiver(&root_str, &random_uuid(), &target, None);
                }
                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];
                assert_eq!(
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await,
                    (0, String::new(), String::new())
                );
                assert_eq!(
                    peers(&config_dir).unwrap().iter().map(|p| p.session_id.as_str()).collect::<Vec<_>>(),
                    vec![srv.thread_id.as_str()]
                );
                assert_eq!(
                    srv.state.borrow().requests.iter().filter(|r| r["method"] == "thread/loaded/list").count(),
                    1
                );
                assert!(
                    srv.state
                        .borrow()
                        .requests
                        .iter()
                        .filter_map(|r| r["params"]["threadId"].as_str())
                        .all(|id| id == srv.thread_id)
                );
                stop_all_receivers(&config_dir).await;
                srv.close();
            }

            // 2. Mixed loaded app-server + recent desktop without probing 20 old desktop receivers.
            {
                let root = temp_dir("rv-mixed-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let srv = FakeAppServer::start(&root_str, &root_str).await;
                let desktop = FakeDesktop::start(&root_str, &root_str, None).await;
                previous_receiver(&root_str, &srv.thread_id, &Target::app_server(&srv.path), None);
                previous_receiver(
                    &root_str,
                    &desktop.thread_id,
                    &Target::desktop(&desktop.path),
                    Some(json!(js::now_ms())),
                );
                for _ in 0..20 {
                    previous_receiver(&root_str, &random_uuid(), &Target::desktop(&desktop.path), Some(json!(1)));
                }
                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];
                assert_eq!(
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await,
                    (0, String::new(), String::new())
                );
                let mut got: Vec<_> = peers(&config_dir).unwrap().into_iter().map(|p| p.session_id).collect();
                got.sort();
                let mut want = vec![srv.thread_id.clone(), desktop.thread_id.clone()];
                want.sort();
                assert_eq!(got, want);
                assert!(
                    desktop
                        .state
                        .borrow()
                        .requests
                        .iter()
                        .filter(|r| r["method"] == "thread-owner-discovery")
                        .all(|r| r["params"]["conversationId"] == desktop.thread_id)
                );
                stop_all_receivers(&config_dir).await;
                desktop.close();
                srv.close();
            }

            // 3. 30-day pruning rules (old deleted, recent/loaded/no-end/active/with-receiver kept, loaded-list failure keeps all).
            {
                let root = temp_dir("rv-prune-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let srv = FakeAppServer::start(&root_str, &root_str).await;
                let target = Target::app_server(&srv.path);
                let old_id = random_uuid();
                let recent_id = random_uuid();
                let no_end_id = random_uuid();
                let active_id = random_uuid();
                let with_row_id = random_uuid();
                let old_f = ended_state(&root_str, &old_id, &target, Some(35));
                let recent_f = ended_state(&root_str, &recent_id, &target, Some(5));
                let loaded_f = ended_state(&root_str, &srv.thread_id, &target, Some(35));
                let no_end_f = ended_state(&root_str, &no_end_id, &target, None);
                let active_f = ended_state(&root_str, &active_id, &target, Some(35));
                let db = Connection::open(&active_f[0]).unwrap();
                db.execute("UPDATE lifecycle SET active=1 WHERE singleton=1", []).unwrap();
                drop(db);
                let with_row_f = ended_state(&root_str, &with_row_id, &target, Some(35));
                let holder =
                    StaleHolder::start(&config_dir, &format!("{root_str}/old"), &with_row_id, Some("prev")).await;

                // Non-UUID sqlite file is ignored cleanly.
                let non_uuid = format!("{root_str}/plugin-state/asb-bridge/not-a-uuid.sqlite");
                fs::write(&non_uuid, b"garbage").unwrap();

                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];
                assert_eq!(
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await,
                    (0, String::new(), String::new())
                );
                assert_eq!(exists_triplet(&old_f), [false, false, false]);
                assert_eq!(exists_triplet(&recent_f), [true, true, true]);
                assert_eq!(exists_triplet(&loaded_f), [true, true, true]);
                assert_eq!(exists_triplet(&no_end_f), [true, true, true]);
                assert_eq!(exists_triplet(&active_f), [true, true, true]);
                assert_eq!(exists_triplet(&with_row_f), [true, true, true]);
                assert!(Path::new(&non_uuid).exists());

                // Failed loaded list keeps old files AND still permits bounded desktop recovery!
                srv.state.borrow_mut().fail_loaded_list = true;
                srv.state.borrow_mut().loaded = false;
                let desktop = FakeDesktop::start(&root_str, &root_str, None).await;
                previous_receiver(
                    &root_str,
                    &desktop.thread_id,
                    &Target::desktop(&desktop.path),
                    Some(json!(js::now_ms())),
                );
                let old2_f = ended_state(&root_str, &random_uuid(), &target, Some(35));
                assert_eq!(
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await,
                    (0, String::new(), String::new())
                );
                assert_eq!(exists_triplet(&old2_f), [true, true, true]);
                assert!(
                    peers(&config_dir).unwrap().iter().any(|p| p.session_id == desktop.thread_id),
                    "desktop session must still revive when app-server loaded list fails"
                );

                stop_all_receivers(&config_dir).await;
                desktop.close();
                holder.close().await;
                srv.close();
            }

            // 4. Desktop burst 30s boundary + invalid timestamps (0, -1, future, +0.5, +Inf, NaN).
            {
                let root = temp_dir("rv-boundary-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let state_dir = format!("{root_str}/plugin-state/asb-bridge");
                let desktop = FakeDesktop::start(&root_str, &root_str, None).await;
                let burst: i64 = 1_609_459_200_000; // 2021-01-01T00:00:00Z
                let target = Target::desktop(&desktop.path);
                previous_receiver(&root_str, &desktop.thread_id, &target, Some(json!(burst - 30_000)));
                previous_receiver(&root_str, &random_uuid(), &target, Some(json!(burst - 30_001)));
                for bad in [json!(0), json!(-1), json!(js::now_ms() + 60_000), json!(burst as f64 + 0.5)] {
                    previous_receiver(&root_str, &random_uuid(), &target, Some(bad));
                }
                // Insert NaN and +Inf directly into SQLite.
                for raw_sql in ["9e999", "NULL"] {
                    let id = random_uuid();
                    let db = Connection::open(format!("{state_dir}/{id}.sqlite")).unwrap();
                    db.execute_batch(&format!(
                        "CREATE TABLE transport (singleton INTEGER PRIMARY KEY, kind TEXT, path TEXT);
                         CREATE TABLE lifecycle (singleton INTEGER PRIMARY KEY, generation TEXT, active INTEGER, ended_at INTEGER);
                         INSERT INTO transport VALUES (1, 'desktop', '{}');
                         INSERT INTO lifecycle VALUES (1, '{}', 0, {raw_sql});",
                        desktop.path,
                        random_uuid()
                    ))
                    .unwrap();
                }
                // Anchor without transport sets newestEnd.
                let anchor_id = random_uuid();
                let anchor =
                    Bridge::open_codex(&anchor_id, &config_dir, &state_dir, &desktop.path, None, None).unwrap();
                anchor.end_session().unwrap();
                anchor.close().await.unwrap();
                let db = Connection::open(format!("{state_dir}/{anchor_id}.sqlite")).unwrap();
                db.execute("UPDATE lifecycle SET ended_at=? WHERE singleton=1", [burst]).unwrap();
                drop(db);

                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];
                assert_eq!(
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await,
                    (0, String::new(), String::new())
                );
                assert_eq!(
                    peers(&config_dir).unwrap().iter().map(|p| p.session_id.as_str()).collect::<Vec<_>>(),
                    vec![desktop.thread_id.as_str()]
                );
                assert!(
                    desktop
                        .state
                        .borrow()
                        .requests
                        .iter()
                        .filter(|r| r["method"] == "thread-owner-discovery")
                        .all(|r| r["params"]["conversationId"] == desktop.thread_id)
                );
                stop_all_receivers(&config_dir).await;
                desktop.close();
            }

            // 5. Stalled desktop probes at initialize / thread-owner-discovery / thread-stream-following-changed.
            for stall_method in ["initialize", "thread-owner-discovery", "thread-stream-following-changed"] {
                let root = temp_dir("rv-timeout-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let desktop = FakeDesktop::start(&root_str, &root_str, None).await;
                desktop.state.borrow_mut().stall_at = Some(stall_method.into());
                previous_receiver(
                    &root_str,
                    &desktop.thread_id,
                    &Target::desktop(&desktop.path),
                    Some(json!(js::now_ms())),
                );
                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];
                let start_t = Instant::now();
                let code = revive(100, &test_env(&env_pairs), Platform::CURRENT).await;
                assert_eq!(code, 0);
                assert!(start_t.elapsed() < Duration::from_secs(3));
                assert!(peers(&config_dir).unwrap_or_default().is_empty());
                until(|| (desktop.connections() == 0).then_some(())).await;
                assert!(desktop.state.borrow().requests.iter().any(|r| r["method"] == stall_method));
                assert!(
                    desktop
                        .state
                        .borrow()
                        .requests
                        .iter()
                        .filter(|r| r["type"] == "request")
                        .all(|r| r["timeoutMs"] == 100)
                );
                desktop.close();
            }

            // 6. Revival removes stale receiver row & key (reused PID) and starts new receiver.
            {
                let root = temp_dir("rv-stale-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let desktop = FakeDesktop::start(&root_str, &root_str, None).await;
                let stale =
                    StaleHolder::start(&config_dir, &format!("{root_str}/old"), &desktop.thread_id, Some("prev")).await;
                previous_receiver(
                    &root_str,
                    &desktop.thread_id,
                    &Target::desktop(&desktop.path),
                    Some(json!(js::now_ms())),
                );
                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];
                assert_eq!(
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await,
                    (0, String::new(), String::new())
                );
                let rows = peers(&config_dir).unwrap();
                assert_eq!(rows.len(), 1);
                assert_ne!(rows[0].pid, stale.pid);
                assert!(!Path::new(&stale.row).exists());
                assert!(!Path::new(&stale.key).exists());
                assert!(pid_alive(stale.pid));
                for p in rows {
                    kill_signal(p.pid, rustix::process::Signal::TERM);
                }
                until(|| peers(&config_dir).unwrap_or_default().is_empty().then_some(())).await;
                stale.close().await;
                desktop.close();
            }

            // 7. Three-thread old shutdown burst with no app-server socket + beginSession preserves ended_at
            //    + per-thread revival failure logs to stderr, returns exit code 1, and continues the sweep.
            {
                let root = temp_dir("rv-burst3-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let state_dir = format!("{root_str}/plugin-state/asb-bridge");
                make_dir(&format!("{root_str}/app-server-control"));
                let threads = [random_uuid(), random_uuid(), random_uuid()];
                let old = random_uuid();
                let legacy = random_uuid();
                let owned: HashSet<String> = threads.iter().chain([&old, &legacy]).cloned().collect();
                let desktop = FakeDesktop::start(&root_str, &root_str, Some(owned)).await;
                let burst: i64 = 1_609_459_200_000;
                let target = Target::desktop(&desktop.path);
                for (i, id) in threads.iter().enumerate() {
                    previous_receiver(&root_str, id, &target, Some(json!(burst - (i as i64) * 1000)));
                }
                previous_receiver(&root_str, &old, &target, Some(json!(burst - 600_000)));
                previous_receiver(&root_str, &legacy, &target, None);

                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];
                assert_eq!(
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await,
                    (0, String::new(), String::new())
                );
                let mut revived: Vec<_> = peers(&config_dir).unwrap().into_iter().map(|p| p.session_id).collect();
                revived.sort();
                let mut want: Vec<_> = threads.to_vec();
                want.sort();
                assert_eq!(revived, want);
                assert_eq!(
                    asb_core::folder::read_dir_sorted(&state_dir)
                        .unwrap()
                        .iter()
                        .filter(|f| f.ends_with(".sqlite"))
                        .count(),
                    5
                );
                // begin_session keeps ended_at intact for later retries.
                let db = Connection::open(format!("{state_dir}/{}.sqlite", threads[0])).unwrap();
                let ended_after: i64 =
                    db.query_row("SELECT ended_at FROM lifecycle WHERE singleton=1", [], |r| r.get(0)).unwrap();
                assert_eq!(ended_after, burst);
                drop(db);
                stop_all_receivers(&config_dir).await;

                // Now fail begin_session inside the per-thread try/catch for threads[0] via a SQLite trigger,
                // verifying exit code 1 with the per-thread message while the remaining threads still revive.
                let bad_db = format!("{state_dir}/{}.sqlite", threads[0]);
                let db = Connection::open(&bad_db).unwrap();
                db.execute_batch(
                    "CREATE TRIGGER fail_begin BEFORE UPDATE ON lifecycle \
                     BEGIN SELECT RAISE(ABORT, 'begin failed'); END;",
                )
                .unwrap();
                drop(db);
                let (code, _out, err) = run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await;
                assert_eq!(code, 1);
                assert!(err.contains(&format!("Receiver revival for {} failed:", threads[0])), "stderr: {err}");
                let mut ok_revived: Vec<_> = peers(&config_dir).unwrap().into_iter().map(|p| p.session_id).collect();
                ok_revived.sort();
                let mut want_ok = vec![threads[1].clone(), threads[2].clone()];
                want_ok.sort();
                assert_eq!(ok_revived, want_ok);

                stop_all_receivers(&config_dir).await;
                desktop.close();
            }
        });
    }

    /// Acceptance item 6: Cross-version interop with the 0.15.8 Bun bundle (`bridge/dist/hook.js`):
    /// - Bun hook + live Rust receiver
    /// - Rust hook + live Bun receiver
    ///
    /// Both match Bun hook + Bun receiver identically (using temporary CODEX_HOME only).
    pub fn test_cross_version_interop_with_0_15_8_bundle() {
        let Some(baseline) = std::env::var_os("ASB_BASELINE") else {
            panic!("set ASB_BASELINE to run cross-version bundle test");
        };
        let bundle_hook = join(&[baseline.to_str().unwrap(), "bridge", "dist", "hook.js"]);
        assert!(Path::new(&bundle_hook).exists(), "missing bundle {bundle_hook}");

        run_local(async {
            let run_bun_hook = |env_pairs: &[(&str, &str)], extra: &[&str], stdin_json: Option<&Value>| {
                let bundle = bundle_hook.clone();
                let env_vec: Vec<(String, String)> =
                    env_pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
                let args: Vec<String> = extra.iter().map(|s| (*s).to_owned()).collect();
                let payload = stdin_json.cloned();
                async move {
                    let mut cmd = Command::new("bun");
                    cmd.arg(&bundle).args(&args);
                    for (k, v) in &env_vec {
                        cmd.env(k, v);
                    }
                    cmd.stdin(if payload.is_some() { Stdio::piped() } else { Stdio::null() })
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    let mut child = cmd.spawn().unwrap();
                    if let Some(p) = payload {
                        let mut stdin = child.stdin.take().unwrap();
                        stdin.write_all(js::stringify(&p).as_bytes()).await.unwrap();
                        drop(stdin);
                    }
                    let out = child.wait_with_output().await.unwrap();
                    (
                        out.status.code().unwrap_or(-1),
                        String::from_utf8_lossy(&out.stdout).into_owned(),
                        String::from_utf8_lossy(&out.stderr).into_owned(),
                    )
                }
            };

            // Run the exact same lifecycle matrix for:
            // (bun, bun), (rust_start + bun_hook), (bun_start + rust_hook)
            for mode in ["bun-bun", "rust-receiver-bun-hook", "bun-receiver-rust-hook"] {
                let root = temp_dir(&format!("asb-xver-{mode}-"));
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                make_dir(&config_dir);
                let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
                let tid = desktop.thread_id.clone();
                let env_pairs = [
                    ("CODEX_HOME", codex_home.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                    ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
                ];
                let start_ev = json!({ "session_id": tid, "cwd": root_str, "hook_event_name": "SessionStart" });
                let end_ev = json!({ "session_id": tid, "cwd": root_str, "hook_event_name": "SessionEnd" });

                // 1. Start receiver using starter implementation.
                let r1 = if mode == "rust-receiver-bun-hook" {
                    run_rust_hook(&env_pairs, &[], Some(&start_ev)).await
                } else {
                    run_bun_hook(&env_pairs, &[], Some(&start_ev)).await
                };
                assert_eq!(r1, (0, String::new(), String::new()), "mode={mode} start");
                let live1 = peers(&config_dir).unwrap();
                assert_eq!(live1.len(), 1, "mode={mode}");
                let pid1 = live1[0].pid;

                // 2. Second SessionStart from the OTHER version sees the live receiver and keeps its PID!
                let r2 = if mode == "bun-receiver-rust-hook" {
                    run_rust_hook(&env_pairs, &[], Some(&start_ev)).await
                } else {
                    run_bun_hook(&env_pairs, &[], Some(&start_ev)).await
                };
                assert_eq!(r2, (0, String::new(), String::new()), "mode={mode} idempotent start");
                let live2 = peers(&config_dir).unwrap();
                assert_eq!(live2.len(), 1, "mode={mode}");
                assert_eq!(live2[0].pid, pid1, "mode={mode} kept same receiver PID");

                // 3. --revive from the OTHER version leaves the live receiver alone!
                let r3 = if mode == "bun-receiver-rust-hook" {
                    run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await
                } else {
                    run_bun_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await
                };
                assert_eq!(r3, (0, String::new(), String::new()), "mode={mode} revive while live");
                assert_eq!(peers(&config_dir).unwrap()[0].pid, pid1, "mode={mode}");

                // 4. SessionEnd from the OTHER version cleanly stops the live receiver and removes its files!
                let r4 = if mode == "bun-receiver-rust-hook" {
                    run_rust_hook(&env_pairs, &[], Some(&end_ev)).await
                } else {
                    run_bun_hook(&env_pairs, &[], Some(&end_ev)).await
                };
                assert_eq!(r4, (0, String::new(), String::new()), "mode={mode} end");
                assert!(peers(&config_dir).unwrap().is_empty(), "mode={mode} cleaned up");
                assert!(!Path::new(&live1[0].messaging_socket_path).exists(), "mode={mode} socket gone");

                stop_all_receivers(&config_dir).await;
                desktop.close();
            }
        });
    }

    /// Real-process Codex MCP server test (`asb codex-mcp`):
    /// - initialize, tools/list (including session_start `_meta.ui.visibility = []`)
    /// - list_sessions opens NO Bridge (no sqlite file created)
    /// - send_message validates arguments BEFORE reading callerThread
    /// - session_start starts the real detached receiver via codex-hook
    /// - single-thread binding error on a second thread ID
    /// - status, inbox (held + policy elicitation)
    /// - stdin EOF exits immediately (revive timers do NOT keep process alive, on_close does NOT run)
    /// - revive timer fires and revives a previously ended thread without overlapping
    pub fn test_codex_mcp_real_process_tools_and_revive_timers() {
        run_local(async {
            let root = temp_dir("asb-mcp-proc-");
            let root_str = path_str(root.path());
            let codex_home = format!("{root_str}/codex");
            let config_dir = format!("{root_str}/claude");
            let state_dir = format!("{codex_home}/plugin-state/asb-bridge");
            make_dir(&format!("{config_dir}/sessions"));
            let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
            let tid = desktop.thread_id.clone();

            // Register one peer agent so send_message can deliver to it.
            let peer_folder = format!("{root_str}/peer");
            make_dir(&peer_folder);
            let mut peer_child =
                Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
            let peer_pid = peer_child.id().unwrap();
            let peer_frames: Rc<RefCell<Vec<Frame>>> = Rc::new(RefCell::new(Vec::new()));
            let pf_c = Rc::clone(&peer_frames);
            let peer_box = inbox(
                &peer_folder,
                move |f| {
                    pf_c.borrow_mut().push(f);
                    Ok(())
                },
                Some(&format!("{peer_pid}.sock")),
                None,
            )
            .unwrap();
            let peer_id = random_uuid();
            let peer_ps = process_start(peer_pid).await.unwrap();
            let peer_row = format!("{config_dir}/sessions/{peer_pid}.json");
            fs::write(
                &peer_row,
                js::stringify(&json!({
                    "pid": peer_pid, "sessionId": peer_id, "name": "peer-agent",
                    "messagingSocketPath": socket_path(&peer_box.address).unwrap(),
                    "cwd": root_str, "peerProtocol": 1, "procStart": peer_ps
                })),
            )
            .unwrap();
            fs::set_permissions(&peer_row, fs::Permissions::from_mode(0o600)).unwrap();

            // 1. Spawn real `codex-mcp` subprocess over stdio.
            let exe = std::env::current_exe().unwrap();
            let mut child = Command::new(exe)
                .arg(CODEX_MCP_COMMAND)
                .env("CODEX_HOME", &codex_home)
                .env("CLAUDE_CONFIG_DIR", &config_dir)
                .env("XDG_RUNTIME_DIR", &root_str)
                .env("CLAUDE_CODE_TMPDIR", &root_str)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap());

            async fn send_rpc(stdin: &mut tokio::process::ChildStdin, v: Value) {
                let mut line = js::stringify(&v);
                line.push('\n');
                stdin.write_all(line.as_bytes()).await.unwrap();
                stdin.flush().await.unwrap();
            }
            async fn read_rpc(stdout: &mut tokio::io::BufReader<tokio::process::ChildStdout>) -> Value {
                let mut line = String::new();
                tokio::io::AsyncBufReadExt::read_line(stdout, &mut line).await.unwrap();
                js::parse(&line).unwrap()
            }

            // Initialize + tools/list.
            send_rpc(&mut stdin, json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2025-11-25", "capabilities": { "elicitation": { "form": {} } }, "clientInfo": { "name": "test", "version": "1.0" } }
            })).await;
            let init_reply = read_rpc(&mut stdout).await;
            assert_eq!(init_reply["result"]["serverInfo"]["name"], "asb-bridge");
            assert_eq!(init_reply["result"]["instructions"], "Message other agents.");

            send_rpc(&mut stdin, json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })).await;
            let tools_reply = read_rpc(&mut stdout).await;
            let tool_names: Vec<&str> = tools_reply["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect();
            assert_eq!(tool_names, vec!["session_start", "list_sessions", "send_message", "status", "inbox"]);
            assert_eq!(tools_reply["result"]["tools"][0]["_meta"], json!({ "ui": { "visibility": [] } }));

            // list_sessions opens NO Bridge (state DB does not exist yet!).
            send_rpc(
                &mut stdin,
                json!({
                    "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                    "params": { "name": "list_sessions", "arguments": {}, "_meta": { "threadId": tid } }
                }),
            )
            .await;
            let list_reply = read_rpc(&mut stdout).await;
            assert!(list_reply["result"]["isError"].is_null());
            assert!(!Path::new(&format!("{state_dir}/{tid}.sqlite")).exists());

            // send_message validates arguments BEFORE callerThread.
            send_rpc(
                &mut stdin,
                json!({
                    "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                    "params": { "name": "send_message", "arguments": { "sessionId": "not-a-uuid", "text": "hi" } }
                }),
            )
            .await;
            let bad_arg_reply = read_rpc(&mut stdout).await;
            assert_eq!(bad_arg_reply["result"]["isError"], true);
            assert_eq!(
                bad_arg_reply["result"]["content"][0]["text"].as_str().unwrap(),
                "Input validation error: sessionId must be a UUID from list_sessions. Nothing sent."
            );

            // session_start with x-codex-turn-metadata JSON string starts real detached receiver!
            send_rpc(
                &mut stdin,
                json!({
                    "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                    "params": {
                        "name": "session_start",
                        "arguments": { "cwd": root_str },
                        "_meta": { "x-codex-turn-metadata": js::stringify(&json!({ "thread_id": tid })) }
                    }
                }),
            )
            .await;
            let start_reply = read_rpc(&mut stdout).await;
            assert_eq!(start_reply["result"], json!({ "content": [] }));
            assert_eq!(peers(&config_dir).unwrap().iter().filter(|p| p.session_id == tid).count(), 1);

            // Second call with a DIFFERENT thread ID fails with single-thread binding error.
            send_rpc(
                &mut stdin,
                json!({
                    "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                    "params": { "name": "status", "arguments": {}, "_meta": { "threadId": random_uuid() } }
                }),
            )
            .await;
            let wrong_tid = read_rpc(&mut stdout).await;
            assert_eq!(wrong_tid["result"]["isError"], true);
            assert!(
                wrong_tid["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("already bound to another Codex task")
            );

            // send_message to peer works end-to-end!
            send_rpc(&mut stdin, json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "send_message", "arguments": { "sessionId": peer_id, "text": "mcp ping" }, "_meta": { "threadId": tid } }
            })).await;
            let send_reply = read_rpc(&mut stdout).await;
            assert!(send_reply["result"]["isError"].is_null(), "send_reply={send_reply}");
            until(|| {
                peer_frames
                    .borrow()
                    .iter()
                    .any(|f| {
                        f.kind == FrameKind::User
                            && f.content().is_some_and(|c| c.to_string_lossy().contains("mcp ping"))
                    })
                    .then_some(())
            })
            .await;

            // inbox policy dialog (elicitation/create -> client accepts policy "hold").
            send_rpc(
                &mut stdin,
                json!({
                    "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                    "params": { "name": "inbox", "arguments": { "view": "policy" }, "_meta": { "threadId": tid } }
                }),
            )
            .await;
            let elicit_req = read_rpc(&mut stdout).await;
            assert_eq!(elicit_req["method"], "elicitation/create");
            send_rpc(
                &mut stdin,
                json!({
                    "jsonrpc": "2.0", "id": elicit_req["id"],
                    "result": { "action": "accept", "content": { "policy": "hold" } }
                }),
            )
            .await;
            let inbox_reply = read_rpc(&mut stdout).await;
            assert!(inbox_reply["result"]["isError"].is_null());
            assert!(
                inbox_reply["result"]["content"][0]["text"].as_str().unwrap().contains("\"inboundPolicy\":\"hold\"")
            );

            // Closing stdin (EOF) exits immediately (< 2 s; 60 s revive timer does NOT keep process alive!).
            let eof_start = Instant::now();
            drop(stdin);
            let exit_status =
                tokio::time::timeout(Duration::from_secs(3), child.wait()).await.expect("mcp exit on EOF").unwrap();
            assert_eq!(exit_status.code(), Some(0));
            assert!(eof_start.elapsed() < Duration::from_secs(2));

            // 2. Verify revive schedule fires and revives a previously ended thread (with short delays).
            stop_all_receivers(&config_dir).await;
            assert!(peers(&config_dir).unwrap().iter().all(|p| p.session_id != tid));
            let env_map = test_env(&[
                ("CODEX_HOME", &codex_home),
                ("CLAUDE_CONFIG_DIR", &config_dir),
                ("XDG_RUNTIME_DIR", &root_str),
                ("CLAUDE_CODE_TMPDIR", &root_str),
            ]);
            let db = Connection::open(format!("{state_dir}/{tid}.sqlite")).unwrap();
            db.execute("UPDATE lifecycle SET active=0, ended_at=? WHERE singleton=1", [js::now_ms()]).unwrap();
            drop(db);
            let (c_w, s_r) = tokio::io::duplex(4096);
            let (_s_w_read, s_w) = tokio::io::duplex(4096);
            let server_task = spawn_local(async move {
                asb_bridge::codex_server::run_codex_server_io(s_r, s_w, env_map, Platform::Linux, &[30, 60]).await
            });
            until(|| (peers(&config_dir).unwrap().iter().filter(|p| p.session_id == tid).count() == 1).then_some(()))
                .await;
            drop(c_w);
            let reason = server_task.await.unwrap().unwrap();
            assert_eq!(reason, asb_bridge::mcp::CloseReason::Eof);

            stop_all_receivers(&config_dir).await;
            let _ = peer_box.close().await;
            let _ = peer_child.kill().await;
            let _ = peer_child.wait().await;
            desktop.close();
        });
    }

    pub fn test_receiver_rejects_bad_generation_after_socket_dir() {
        run_local(async {
            let root = temp_dir("uds-bad-gen-");
            let root_str = path_str(root.path());
            let codex_home = format!("{root_str}/codex");
            let config_dir = format!("{root_str}/claude");
            make_dir(&config_dir);
            let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
            let exe = std::env::current_exe().unwrap();
            let mut child = Command::new(exe)
                .arg(CODEX_HOOK_COMMAND)
                .arg(CODEX_HOOK_RECEIVE_FLAG)
                .env("CODEX_HOME", &codex_home)
                .env("CLAUDE_CONFIG_DIR", &config_dir)
                .env("XDG_RUNTIME_DIR", &root_str)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin
                .write_all(
                    (js::stringify(&json!({
                        "session_id": desktop.thread_id, "cwd": root_str, "hook_event_name": "SessionStart"
                    })) + "\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            stdin.flush().await.unwrap();
            // Keep stdin open until child writes error line on stdout and exits 0.
            let out = child.wait_with_output().await.unwrap();
            drop(stdin);
            assert_eq!(out.status.code(), Some(0));
            let line = String::from_utf8_lossy(&out.stdout);
            let parsed = js::parse(line.trim()).unwrap();
            assert!(parsed["error"].as_str().unwrap().contains("Invalid input"));
            // socketDirectory ran BEFORE uuid.parse(generation), so cc-socks was created!
            assert!(Path::new(&format!("{root_str}/cc-socks")).exists());
            desktop.close();
        });
    }

    /// When the registry row is deleted and runtime changes,
    /// - app-server receiver exits immediately with exit code 1 while its socket file and SQLite `receiver` row stay,
    ///   and a subsequent `SessionStart` creates a fresh receiver cleanly;
    /// - desktop receiver closes normally with exit code 0, removing its socket file and SQLite `receiver` row.
    pub fn test_receiver_state_update_failure_exits_app_server_and_closes_desktop() {
        run_local(async {
            // 1. App-server receiver: deleting the registry row + runtime change -> exit 1, socket & receiver row stay.
            {
                let root = temp_dir("asb-a1-app-");
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                let state_dir = format!("{codex_home}/plugin-state/asb-bridge");
                make_dir(&config_dir);
                let srv = FakeAppServer::start(&codex_home, &root_str).await;
                let tid = srv.thread_id.clone();

                let prep = Bridge::open_codex(
                    &tid,
                    &config_dir,
                    &state_dir,
                    &format!("{codex_home}/ipc/ipc.sock"),
                    None,
                    None,
                )
                .unwrap();
                prep.set_target(&Target::app_server(&srv.path)).unwrap();
                let gen0 = prep.begin_session(None).unwrap().unwrap();
                drop(prep);

                let exe = std::env::current_exe().unwrap();
                let mut child = Command::new(exe)
                    .arg(CODEX_HOOK_COMMAND)
                    .arg(CODEX_HOOK_RECEIVE_FLAG)
                    .env("CODEX_HOME", &codex_home)
                    .env("CLAUDE_CONFIG_DIR", &config_dir)
                    .env("XDG_RUNTIME_DIR", &root_str)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin
                    .write_all(
                        (js::stringify(&json!({
                            "session_id": tid,
                            "cwd": root_str,
                            "hook_event_name": "SessionStart",
                            "generation": gen0,
                            "target": { "kind": "app-server", "path": srv.path }
                        })) + "\n")
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
                stdin.flush().await.unwrap();
                let mut stdout_lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
                let ready_line = tokio::time::timeout(Duration::from_secs(5), stdout_lines.next_line())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert_eq!(js::parse(&ready_line).unwrap()["ready"], json!(true));

                let live = peers(&config_dir).unwrap();
                assert_eq!(live.len(), 1);
                let old_pid = live[0].pid;
                let old_sock = live[0].messaging_socket_path.clone();
                assert!(Path::new(&old_sock).exists());

                // Delete the receiver's registry row, then change runtime on app-server.
                fs::remove_file(format!("{config_dir}/sessions/{old_pid}.json")).unwrap();
                srv.set_status("active");

                let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.unwrap().unwrap();
                drop(stdin);
                assert_eq!(status.code(), Some(1), "app-server receiver must exit 1 on double update_runtime failure");
                assert!(Path::new(&old_sock).exists(), "socket file must stay after abrupt exit(1)");

                let db = Connection::open(format!("{state_dir}/{tid}.sqlite")).unwrap();
                let row_pid: Option<u32> =
                    db.query_row("SELECT pid FROM receiver WHERE singleton=1", [], |r| r.get(0)).ok();
                assert_eq!(row_pid, Some(old_pid), "SQLite receiver row must stay after abrupt exit(1)");
                drop(db);

                // Next SessionStart cleans up and creates a fresh receiver.
                let env_pairs = [
                    ("CODEX_HOME", codex_home.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];
                let start_ev = json!({ "session_id": tid, "cwd": root_str, "hook_event_name": "SessionStart" });
                assert_eq!(run_rust_hook(&env_pairs, &[], Some(&start_ev)).await, (0, String::new(), String::new()));
                let fresh = peers(&config_dir).unwrap();
                assert_eq!(fresh.len(), 1);
                assert_ne!(fresh[0].pid, old_pid);

                stop_all_receivers(&config_dir).await;
                srv.close();
            }

            // 2. Desktop receiver: deleting the registry row + runtime change -> normal close (exit 0), socket & row cleared.
            {
                let root = temp_dir("asb-a1-desk-");
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                let state_dir = format!("{codex_home}/plugin-state/asb-bridge");
                make_dir(&config_dir);
                let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
                let tid = desktop.thread_id.clone();

                let prep = Bridge::open_codex(&tid, &config_dir, &state_dir, &desktop.path, None, None).unwrap();
                prep.set_target(&Target::desktop(&desktop.path)).unwrap();
                let gen0 = prep.begin_session(None).unwrap().unwrap();
                drop(prep);

                let exe = std::env::current_exe().unwrap();
                let mut child = Command::new(exe)
                    .arg(CODEX_HOOK_COMMAND)
                    .arg(CODEX_HOOK_RECEIVE_FLAG)
                    .env("CODEX_HOME", &codex_home)
                    .env("CLAUDE_CONFIG_DIR", &config_dir)
                    .env("XDG_RUNTIME_DIR", &root_str)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin
                    .write_all(
                        (js::stringify(&json!({
                            "session_id": tid,
                            "cwd": root_str,
                            "hook_event_name": "SessionStart",
                            "generation": gen0,
                            "target": { "kind": "desktop", "path": desktop.path }
                        })) + "\n")
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
                stdin.flush().await.unwrap();
                let mut stdout_lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
                let ready_line = tokio::time::timeout(Duration::from_secs(5), stdout_lines.next_line())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert_eq!(js::parse(&ready_line).unwrap()["ready"], json!(true));

                let live = peers(&config_dir).unwrap();
                assert_eq!(live.len(), 1);
                let old_pid = live[0].pid;
                let old_sock = live[0].messaging_socket_path.clone();

                fs::remove_file(format!("{config_dir}/sessions/{old_pid}.json")).unwrap();
                desktop.send_status_patch("active");

                let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.unwrap().unwrap();
                drop(stdin);
                assert_eq!(status.code(), Some(0), "desktop receiver must close normally on update_runtime error");
                assert!(!Path::new(&old_sock).exists(), "desktop socket file must be removed on close");

                let db = Connection::open(format!("{state_dir}/{tid}.sqlite")).unwrap();
                let row_pid: Option<u32> =
                    db.query_row("SELECT pid FROM receiver WHERE singleton=1", [], |r| r.get(0)).ok();
                assert_eq!(row_pid, None, "desktop SQLite receiver row must be cleared on close");
                drop(db);

                desktop.close();
            }
        });
    }

    /// Errors at each place of the hook, the receiver, and the revive sweep, with real processes.
    pub fn test_hook_receiver_and_sweep_errors() {
        use std::os::unix::process::ExitStatusExt as _;
        run_local(async {
            // A1: state folder is a regular file -> receiver exits 1 with empty stdout (no {"error":...} line).
            {
                let root = temp_dir("asb-n2-a1-");
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                make_dir(&format!("{codex_home}/plugin-state"));
                make_dir(&config_dir);
                fs::write(format!("{codex_home}/plugin-state/asb-bridge"), b"not-a-dir").unwrap();

                let exe = std::env::current_exe().unwrap();
                let mut child = Command::new(exe)
                    .arg(CODEX_HOOK_COMMAND)
                    .arg(CODEX_HOOK_RECEIVE_FLAG)
                    .env("CODEX_HOME", &codex_home)
                    .env("CLAUDE_CONFIG_DIR", &config_dir)
                    .env("XDG_RUNTIME_DIR", &root_str)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin
                    .write_all(
                        (js::stringify(&json!({
                            "session_id": random_uuid(),
                            "cwd": root_str,
                            "hook_event_name": "SessionStart",
                            "generation": random_uuid()
                        })) + "\n")
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
                stdin.flush().await.unwrap();
                let out =
                    tokio::time::timeout(Duration::from_secs(5), child.wait_with_output()).await.unwrap().unwrap();
                drop(stdin);
                assert_eq!(out.status.code(), Some(1), "A1: receiver must exit 1");
                assert!(out.stdout.is_empty(), "A1: receiver must write no readiness line, got {:?}", out.stdout);
                assert!(!out.stderr.is_empty(), "A1: receiver must log error on stderr");
            }

            // A3: run_hook close error replaces earlier body error (finally semantics).
            {
                let root = temp_dir("asb-n2-a3-");
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                let state_dir = format!("{codex_home}/plugin-state/asb-bridge");
                make_dir(&config_dir);
                let tid = random_uuid();
                let b = Bridge::open_codex(
                    &tid,
                    &config_dir,
                    &state_dir,
                    &format!("{codex_home}/ipc/ipc.sock"),
                    None,
                    None,
                )
                .unwrap();
                b.close().await.unwrap();
                let db = Connection::open(format!("{state_dir}/{tid}.sqlite")).unwrap();
                db.execute_batch(
                    "CREATE TRIGGER fail_close BEFORE UPDATE ON runtime \
                     BEGIN SELECT RAISE(ABORT, 'close exploded'); END;",
                )
                .unwrap();
                drop(db);

                let env_pairs = [
                    ("CODEX_HOME", codex_home.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];
                let ev = json!({ "session_id": tid, "cwd": root_str, "hook_event_name": "SessionStart" });
                let (code, _out, err) = run_rust_hook(&env_pairs, &[], Some(&ev)).await;
                assert_eq!(code, 1);
                assert_eq!(err.trim(), "close exploded", "A3: close error must replace body error");
            }

            // A4: two tasks in revive; first fails open_codex or close outside try/catch -> stops sweep with bare error.
            {
                let root = temp_dir("asb-n2-a4-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let state_dir = format!("{root_str}/plugin-state/asb-bridge");
                make_dir(&config_dir);
                let mut ids = [random_uuid(), random_uuid()];
                ids.sort();
                let owned: HashSet<String> = ids.iter().cloned().collect();
                let desktop = FakeDesktop::start(&root_str, &root_str, Some(owned)).await;
                let target = Target::desktop(&desktop.path);
                let now = js::now_ms();
                for id in &ids {
                    previous_receiver(&root_str, id, &target, Some(json!(now)));
                }
                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                ];

                // (a) First task's DB is read-only (0o400) -> Bridge::open_codex fails outside try/catch.
                let first_db = format!("{state_dir}/{}.sqlite", ids[0]);
                fs::set_permissions(&first_db, fs::Permissions::from_mode(0o400)).unwrap();
                let (code, _out, err) = run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await;
                fs::set_permissions(&first_db, fs::Permissions::from_mode(0o600)).unwrap();
                assert_eq!(code, 1);
                assert!(!err.is_empty());
                assert!(!err.contains("Receiver revival for "), "A4a: must log bare error, got: {err}");
                assert!(peers(&config_dir).unwrap_or_default().is_empty(), "A4a: second task must not be tried");

                // (b) First task's state.close() fails via trigger (fires only after receiver row exists) ->
                // stops sweep with bare error, second task untouched.
                let prep = Bridge::open_codex(&ids[0], &config_dir, &state_dir, &desktop.path, None, None).unwrap();
                prep.close().await.unwrap();
                let db = Connection::open(&first_db).unwrap();
                db.execute_batch(
                    "CREATE TRIGGER fail_revive_close BEFORE UPDATE ON runtime \
                     WHEN OLD.hop_token IS NOT NULL AND NEW.hop_token = OLD.hop_token \
                     AND OLD.status = 'idle' AND NEW.status = 'idle' \
                     BEGIN SELECT RAISE(ABORT, 'revive close failed'); END;",
                )
                .unwrap();
                drop(db);
                let (code2, _out2, err2) = run_rust_hook(&env_pairs, &[CODEX_HOOK_REVIVE_FLAG], None).await;
                assert_eq!(code2, 1);
                assert_eq!(err2.trim(), "revive close failed", "A4b: close error must stop sweep with bare message");
                let live_ids: Vec<String> =
                    peers(&config_dir).unwrap_or_default().into_iter().map(|p| p.session_id).collect();
                assert!(!live_ids.contains(&ids[1]), "A4b: second task must not be tried after first close error");
                stop_all_receivers(&config_dir).await;
                desktop.close();
            }

            // A5: stdin with leading UTF-8 BOM and invalid UTF-8 bytes decodes lossily and succeeds.
            {
                let root = temp_dir("asb-n2-a5-");
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                make_dir(&config_dir);
                let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
                let mut raw = vec![0xef, 0xbb, 0xbf];
                let prefix = format!(
                    "{{\"session_id\":\"{}\",\"cwd\":{},\"hook_event_name\":\"SessionStart\",\"extra\":\"",
                    desktop.thread_id,
                    js::stringify(&json!(root_str))
                );
                raw.extend_from_slice(prefix.as_bytes());
                raw.extend_from_slice(b"\xff\xfe\"}\n");

                let exe = std::env::current_exe().unwrap();
                let mut child = Command::new(exe)
                    .arg(CODEX_HOOK_COMMAND)
                    .env("CODEX_HOME", &codex_home)
                    .env("CLAUDE_CONFIG_DIR", &config_dir)
                    .env("XDG_RUNTIME_DIR", &root_str)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin.write_all(&raw).await.unwrap();
                drop(stdin);
                let out =
                    tokio::time::timeout(Duration::from_secs(5), child.wait_with_output()).await.unwrap().unwrap();
                assert_eq!(
                    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned()),
                    (Some(0), String::new()),
                    "A5: BOM + bad UTF-8 must succeed"
                );
                assert_eq!(peers(&config_dir).unwrap().len(), 1);
                stop_all_receivers(&config_dir).await;
                desktop.close();
            }

            // A6: receiver dies before reading its stdin -> hook reports "Receiver exited before readiness".
            {
                let root = temp_dir("asb-n2-a6-");
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                make_dir(&config_dir);
                let env_pairs = [
                    ("CODEX_HOME", codex_home.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                    ("ASB_TEST_DIE_IMMEDIATELY", "1"),
                ];
                let ev = json!({ "session_id": random_uuid(), "cwd": root_str, "hook_event_name": "SessionStart" });
                let (code, _out, err) = run_rust_hook(&env_pairs, &[], Some(&ev)).await;
                assert_eq!(code, 1);
                assert_eq!(err.trim(), "Receiver exited before readiness", "A6: stderr={err}");
            }

            // A7: second SIGTERM (and second SIGINT) while close() is blocked ends the receiver immediately with that signal.
            for (sig, expected_num) in [(rustix::process::Signal::TERM, 15), (rustix::process::Signal::INT, 2)] {
                let root = temp_dir("asb-n2-a7-");
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                let state_dir = format!("{codex_home}/plugin-state/asb-bridge");
                make_dir(&config_dir);
                let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
                let tid = desktop.thread_id.clone();

                let prep = Bridge::open_codex(&tid, &config_dir, &state_dir, &desktop.path, None, None).unwrap();
                prep.set_target(&Target::desktop(&desktop.path)).unwrap();
                let gen0 = prep.begin_session(None).unwrap().unwrap();
                drop(prep);

                let exe = std::env::current_exe().unwrap();
                let mut child = Command::new(exe)
                    .arg(CODEX_HOOK_COMMAND)
                    .arg(CODEX_HOOK_RECEIVE_FLAG)
                    .env("CODEX_HOME", &codex_home)
                    .env("CLAUDE_CONFIG_DIR", &config_dir)
                    .env("XDG_RUNTIME_DIR", &root_str)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let pid = child.id().unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin
                    .write_all(
                        (js::stringify(&json!({
                            "session_id": tid, "cwd": root_str, "hook_event_name": "SessionStart", "generation": gen0
                        })) + "\n")
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
                stdin.flush().await.unwrap();
                let mut stdout_lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
                let ready_line = tokio::time::timeout(Duration::from_secs(5), stdout_lines.next_line())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert_eq!(js::parse(&ready_line).unwrap()["ready"], json!(true));
                drop(stdin);

                // Hold an exclusive SQLite lock so receiver's bridge.close() blocks on busy_timeout (5 s).
                let lock_db = Connection::open(format!("{state_dir}/{tid}.sqlite")).unwrap();
                lock_db.execute_batch("BEGIN EXCLUSIVE;").unwrap();

                // First signal starts close(), which blocks on the DB lock.
                kill_signal(pid, sig);
                sleep(Duration::from_millis(120)).await;
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "receiver should still be inside close() after 1st signal"
                );

                // Second signal of the same kind must terminate immediately with that signal.
                let t0 = Instant::now();
                kill_signal(pid, sig);
                let status = tokio::time::timeout(Duration::from_secs(2), child.wait()).await.unwrap().unwrap();
                assert!(t0.elapsed() < Duration::from_secs(1), "A7: 2nd signal must kill immediately");
                assert_eq!(status.signal(), Some(expected_num), "A7: expected signal {expected_num}, got {status:?}");
                drop(lock_db);
                desktop.close();
            }
        });
    }

    /// The stdio of the MCP server:
    /// - E1: MCP server with a full unread stdout pipe still runs its first revive; closed stdout exits 1.
    /// - E3: stdin read error gives end-of-input (`CloseReason::Eof`) without failing `McpServer::run`.
    /// - E4: `spawn_session_start` ignores stdin write error so fast-exiting hook stderr is preserved.
    pub fn test_mcp_with_a_full_stdout_and_an_early_hook_end() {
        use asb_bridge::codex_server::spawn_session_start;
        use asb_bridge::mcp::{CloseReason, McpServer, ServerConfig};
        use std::pin::Pin;
        use std::task::{Context, Poll};
        use tokio::io::{AsyncRead, ReadBuf};

        run_local(async {
            // E3: failing AsyncRead produces Ok(CloseReason::Eof).
            struct ErrReader;
            impl AsyncRead for ErrReader {
                fn poll_read(
                    self: Pin<&mut Self>,
                    _cx: &mut Context<'_>,
                    _buf: &mut ReadBuf<'_>,
                ) -> Poll<io::Result<()>> {
                    Poll::Ready(Err(io::Error::new(ErrorKind::BrokenPipe, "synthetic stdin error")))
                }
            }
            let server = McpServer::new(ServerConfig::default(), vec![]);
            let reason = server.run(ErrReader, tokio::io::sink()).await.unwrap();
            assert_eq!(reason, CloseReason::Eof);

            // E4: spawn_session_start preserves stderr when hook exits before reading stdin.
            {
                let root = temp_dir("asb-n2-e4-");
                let root_str = path_str(root.path());
                let env = test_env(&[
                    ("CODEX_HOME", &format!("{root_str}/codex")),
                    ("CLAUDE_CONFIG_DIR", &format!("{root_str}/claude")),
                    ("XDG_RUNTIME_DIR", &root_str),
                    ("ASB_TEST_HOOK_FAIL_FAST", "1"),
                ]);
                let err = spawn_session_start(&random_uuid(), &root_str, &env).await.unwrap_err();
                assert_eq!(err.to_string(), "early hook failure stderr");
            }

            // E1: full unread stdout pipe does NOT block the 1 s revive timer; closed stdout exits 1.
            {
                let root = temp_dir("asb-n2-e1-");
                let root_str = path_str(root.path());
                let codex_home = format!("{root_str}/codex");
                let config_dir = format!("{root_str}/claude");
                make_dir(&config_dir);
                let desktop = FakeDesktop::start(&codex_home, &root_str, None).await;
                let tid = desktop.thread_id.clone();
                previous_receiver(&codex_home, &tid, &Target::desktop(&desktop.path), Some(json!(js::now_ms())));

                let exe = std::env::current_exe().unwrap();
                let mut child = Command::new(exe)
                    .arg(CODEX_MCP_COMMAND)
                    .env("CODEX_HOME", &codex_home)
                    .env("CLAUDE_CONFIG_DIR", &config_dir)
                    .env("XDG_RUNTIME_DIR", &root_str)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = child.stdin.take().unwrap();
                // Deliberately keep stdout pipe open and NEVER read from it!
                let unread_stdout = child.stdout.take().unwrap();

                // Flood stdout with 250 `tools/list` responses (~500 KiB > 64 KiB Linux pipe buffer).
                let mut flood = String::new();
                for i in 1..=250 {
                    flood.push_str(&js::stringify(&json!({ "jsonrpc": "2.0", "id": i, "method": "tools/list" })));
                    flood.push('\n');
                }
                stdin.write_all(flood.as_bytes()).await.unwrap();
                stdin.flush().await.unwrap();

                // Even with stdout completely full, the 1 s revive timer MUST still fire and revive `tid`.
                until(|| {
                    peers(&config_dir)
                        .ok()
                        .and_then(|rows| (rows.len() == 1 && rows[0].session_id == tid).then_some(()))
                })
                .await;

                // Now drop the unread stdout pipe and send one request -> broken pipe exits process with code 1.
                drop(unread_stdout);
                let _ = stdin
                    .write_all(
                        (js::stringify(&json!({ "jsonrpc": "2.0", "id": 999, "method": "ping" })) + "\n").as_bytes(),
                    )
                    .await;
                let _ = stdin.flush().await;
                let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.unwrap().unwrap();
                assert_eq!(status.code(), Some(1), "E1: closed stdout pipe must exit 1");
                drop(stdin);

                stop_all_receivers(&config_dir).await;
                desktop.close();
            }
        });
    }

    pub fn test_r1_concurrent_state_open_40_times_and_readonly_0400() {
        run_local(async {
            let exe = asb_core::program::own_program().unwrap();
            let root = temp_dir("r1-open-");
            let root_str = path_str(root.path());
            let state_dir = format!("{root_str}/state");
            let config_dir = format!("{root_str}/claude");
            make_dir(&state_dir);
            make_dir(&config_dir);

            // 1. Two processes open the same new SQLite state file simultaneously, 40 times: 0 "database is locked".
            let mut locked_count = 0usize;
            for _ in 0..40 {
                let tid = random_uuid();
                let a = Command::new(exe)
                    .args(["--r1-open", &state_dir, &config_dir, &tid])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let b = Command::new(exe)
                    .args(["--r1-open", &state_dir, &config_dir, &tid])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let (out_a, out_b) = tokio::join!(a.wait_with_output(), b.wait_with_output());
                for out in [out_a.unwrap(), out_b.unwrap()] {
                    if !out.status.success() {
                        let err = String::from_utf8_lossy(&out.stderr);
                        if err.contains("database is locked") {
                            locked_count += 1;
                        } else {
                            // `duplicate column name` can happen in both 1.26.0 and Rust during concurrent migration.
                            assert!(err.contains("duplicate column name"), "unexpected concurrent open error: {err}");
                        }
                    }
                }
            }
            assert_eq!(locked_count, 0, "R1: concurrent state open must never fail with database is locked");

            // 2. Existing state file with mode 0400 still opens and serves status().
            let ro_tid = random_uuid();
            let b = Bridge::open_codex(&ro_tid, &config_dir, &state_dir, "/tmp/unused.sock", None, None).unwrap();
            b.close().await.unwrap();
            let db_file = format!("{state_dir}/{ro_tid}.sqlite");
            fs::set_permissions(&db_file, fs::Permissions::from_mode(0o400)).unwrap();
            let ro = Bridge::open_codex(&ro_tid, &config_dir, &state_dir, "/tmp/unused.sock", None, None).unwrap();
            assert_eq!(ro.status().unwrap().to_value()["threadId"], ro_tid);
            let _ = ro.close().await;
            let _ = fs::set_permissions(&db_file, fs::Permissions::from_mode(0o600));
        });
    }

    pub fn test_p6_failed_receiver_start_reports_real_error_and_does_not_hold_shutdown() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::UnixListener;

        fn frame(val: &Value) -> Vec<u8> {
            let body = js::stringify(val);
            let mut out = Vec::with_capacity(4 + body.len());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(body.as_bytes());
            out
        }

        run_local(async {
            // 1. Desktop IPC sends bad JSON "x" during watch_codex -> hook reports the real JSON Parse error.
            {
                let root = temp_dir("p6-bad-json-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                make_dir(&config_dir);
                make_dir(&format!("{root_str}/ipc"));
                let sock_path = format!("{root_str}/ipc/ipc.sock");
                let listener = UnixListener::bind(&sock_path).unwrap();
                fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).unwrap();
                let tid = random_uuid();

                let srv = spawn_local(async move {
                    let (mut s, _) = listener.accept().await.unwrap();
                    let mut tmp = [0u8; 4096];
                    let _ = s.read(&mut tmp).await;
                    // Send a valid-length frame containing raw invalid JSON "x", then close.
                    let mut bad = Vec::with_capacity(5);
                    bad.extend_from_slice(&1u32.to_le_bytes());
                    bad.push(b'x');
                    let _ = s.write_all(&bad).await;
                    let _ = s.shutdown().await;
                });

                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                    ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
                    ("CODEX_IPC_SOCKET", sock_path.as_str()),
                ];
                let (c, _o, e) = run_rust_hook(
                    &env_pairs,
                    &[],
                    Some(&json!({ "session_id": tid, "cwd": root_str, "hook_event_name": "SessionStart" })),
                )
                .await;
                srv.await.unwrap();
                assert_eq!(c, 1);
                assert!(
                    e.contains("JSON Parse error: Unexpected identifier \"x\""),
                    "P6: expected real Desktop IPC parse error, got: {e:?}"
                );
                assert!(!e.contains("Receiver exited before readiness"), "P6: lost startup reason: {e:?}");
            }

            // 2. Desktop IPC disconnects while bridge.start() delivers a pending message -> hook reports
            //    "Codex disconnected during receiver startup", not "Receiver exited before readiness".
            {
                let root = temp_dir("p6-pendcut-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let state_dir = format!("{root_str}/plugin-state/asb-bridge");
                make_dir(&config_dir);
                make_dir(&format!("{root_str}/ipc"));
                let sock_path = format!("{root_str}/ipc/ipc.sock");
                let listener = UnixListener::bind(&sock_path).unwrap();
                fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).unwrap();
                let tid = random_uuid();

                // Seed a pending inbound message so bridge.start() tries to deliver it over Desktop IPC.
                let seed_bridge = Bridge::open_codex(&tid, &config_dir, &state_dir, &sock_path, None, None).unwrap();
                seed_bridge.close().await.unwrap();
                let db = Connection::open(format!("{state_dir}/{tid}.sqlite")).unwrap();
                db.execute(
                    "INSERT INTO messages (id,peer_id,direction,text,status,kind,phone_input) \
                     VALUES (?1,?2,'in','hello','pending','message',1)",
                    rusqlite::params![random_uuid(), random_uuid()],
                )
                .unwrap();
                drop(db);

                let tid_s = tid.clone();
                let root_s = root_str.clone();
                let srv = spawn_local(async move {
                    async fn read_f(s: &mut tokio::net::UnixStream, buf: &mut Vec<u8>) -> Value {
                        let mut tmp = [0u8; 4096];
                        loop {
                            if buf.len() >= 4 {
                                let l = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
                                if buf.len() >= 4 + l {
                                    let b = buf[4..4 + l].to_vec();
                                    buf.drain(..4 + l);
                                    return js::parse(&String::from_utf8_lossy(&b)).unwrap();
                                }
                            }
                            let n = s.read(&mut tmp).await.unwrap();
                            buf.extend_from_slice(&tmp[..n]);
                        }
                    }

                    // Connection 1: watch_codex completes initialize, discovery, following=true -> idle snapshot.
                    let (mut watch_s, _) = listener.accept().await.unwrap();
                    let mut buf = Vec::new();
                    let init = read_f(&mut watch_s, &mut buf).await;
                    watch_s
                        .write_all(&frame(&json!({
                            "type": "response", "requestId": init["requestId"],
                            "handledByClientId": "owner-1", "resultType": "success",
                            "result": { "clientId": "cli-watch" }
                        })))
                        .await
                        .unwrap();
                    let disc = read_f(&mut watch_s, &mut buf).await;
                    watch_s
                        .write_all(&frame(&json!({
                            "type": "response", "requestId": disc["requestId"],
                            "handledByClientId": "owner-1", "resultType": "success",
                            "result": { "supportsUntrustedAppInput": true }
                        })))
                        .await
                        .unwrap();
                    let _follow = read_f(&mut watch_s, &mut buf).await;
                    watch_s
                        .write_all(&frame(&json!({
                            "type": "broadcast", "sourceClientId": "owner-1",
                            "method": "thread-stream-state-changed", "version": 11,
                            "params": {
                                "conversationId": tid_s,
                                "change": {
                                    "type": "snapshot",
                                    "conversationState": {
                                        "cwd": root_s,
                                        "threadRuntimeStatus": { "type": "idle" },
                                        "currentPermissions": { "approvalPolicy": "on-request" }
                                    }
                                }
                            }
                        })))
                        .await
                        .unwrap();

                    // Connection 2: bridge.start()'s pending delivery connects -> drop watch_s first so on_disconnect
                    // starts State::close() while bridge.start() is still blocked on deliver_s, then drop deliver_s!
                    let (deliver_s, _) = listener.accept().await.unwrap();
                    drop(watch_s);
                    sleep(Duration::from_millis(50)).await;
                    drop(deliver_s);
                });

                let env_pairs = [
                    ("CODEX_HOME", root_str.as_str()),
                    ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                    ("XDG_RUNTIME_DIR", root_str.as_str()),
                    ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
                    ("CODEX_IPC_SOCKET", sock_path.as_str()),
                ];
                let (c, _o, e) = run_rust_hook(
                    &env_pairs,
                    &[],
                    Some(&json!({ "session_id": tid, "cwd": root_str, "hook_event_name": "SessionStart" })),
                )
                .await;
                srv.await.unwrap();
                assert_eq!(c, 1);
                assert!(
                    e.contains("Codex disconnected during receiver startup"),
                    "P6: expected disconnect during startup error, got: {e:?}"
                );
            }

            // 3. Startup still waiting on a silent Desktop socket must NOT hold SIGTERM exit.
            {
                let root = temp_dir("p6-silent-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                make_dir(&config_dir);
                make_dir(&format!("{root_str}/ipc"));
                let sock_path = format!("{root_str}/ipc/ipc.sock");
                let listener = UnixListener::bind(&sock_path).unwrap();
                fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).unwrap();
                let tid = random_uuid();
                let generation = random_uuid();
                let exe = asb_core::program::own_program().unwrap();

                let mut child = Command::new(exe)
                    .args([CODEX_HOOK_COMMAND, CODEX_HOOK_RECEIVE_FLAG])
                    .env_clear()
                    .env("PATH", std::env::var("PATH").unwrap_or_default())
                    .env("CODEX_HOME", &root_str)
                    .env("CLAUDE_CONFIG_DIR", &config_dir)
                    .env("XDG_RUNTIME_DIR", &root_str)
                    .env("CLAUDE_CODE_TMPDIR", &root_str)
                    .env("CODEX_IPC_SOCKET", &sock_path)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = child.stdin.take().unwrap();
                let ev = format!(
                    "{}\n",
                    js::stringify(&json!({
                        "session_id": tid, "cwd": root_str, "hook_event_name": "SessionStart", "generation": generation
                    }))
                );
                stdin.write_all(ev.as_bytes()).await.unwrap();
                stdin.flush().await.unwrap();
                // Wait until receiver connects to the silent socket, then send SIGTERM.
                let (_held_conn, _) =
                    tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
                let pid = rustix::process::Pid::from_raw(child.id().unwrap() as i32).unwrap();
                let t0 = Instant::now();
                rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
                let status = tokio::time::timeout(Duration::from_secs(2), child.wait()).await.unwrap().unwrap();
                assert_eq!(status.code(), Some(0));
                assert!(t0.elapsed() < Duration::from_secs(1), "P6: blocked startup held exit: {:?}", t0.elapsed());
                drop(stdin);
            }
        });
    }

    pub fn test_p10_blocked_sigterm_in_parent_and_r2_negative_or_huge_pid() {
        run_local(async {
            let root = temp_dir("p10-sigmask-");
            let root_str = path_str(root.path());
            let config_dir = format!("{root_str}/claude");
            let state_dir = format!("{root_str}/plugin-state/asb-bridge");
            make_dir(&config_dir);
            let desktop = FakeDesktop::start(&root_str, &root_str, None).await;
            let exe = asb_core::program::own_program().unwrap();

            // 1. P10: Run SessionStart and SessionEnd from a parent process that has SIGTERM blocked.
            let out = Command::new(exe)
                .args(["--p10-blocked-term", &root_str, &config_dir, &desktop.path, &desktop.thread_id])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await
                .unwrap();
            assert!(
                out.status.success(),
                "P10 failed: stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(peers(&config_dir).unwrap().is_empty(), "P10: receiver must be gone after SessionEnd");

            // 2. R2: negative pid (-5) in receiver row -> SessionEnd gets ESRCH and succeeds, SessionStart replaces it.
            let env_pairs = [
                ("CODEX_HOME", root_str.as_str()),
                ("CLAUDE_CONFIG_DIR", config_dir.as_str()),
                ("XDG_RUNTIME_DIR", root_str.as_str()),
                ("CLAUDE_CODE_TMPDIR", root_str.as_str()),
                ("CODEX_IPC_SOCKET", desktop.path.as_str()),
            ];
            let db = Connection::open(format!("{state_dir}/{}.sqlite", desktop.thread_id)).unwrap();
            db.execute("INSERT OR REPLACE INTO receiver VALUES (1, -5, 'old-start')", []).unwrap();
            drop(db);
            let (c1, o1, e1) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": desktop.thread_id, "cwd": root_str, "hook_event_name": "SessionEnd" })),
            )
            .await;
            assert_eq!((c1, o1.as_str(), e1.as_str()), (0, "", ""), "R2: SessionEnd with pid=-5 must succeed");
            let (c2, o2, e2) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": desktop.thread_id, "cwd": root_str, "hook_event_name": "SessionStart" })),
            )
            .await;
            assert_eq!((c2, o2.as_str(), e2.as_str()), (0, "", ""), "R2: SessionStart over pid=-5 must replace row");
            stop_all_receivers(&config_dir).await;

            // 3. R2: pid above 32 bits (99999999999999) fails with Bun's exact ERR_INVALID_ARG_TYPE message.
            let db = Connection::open(format!("{state_dir}/{}.sqlite", desktop.thread_id)).unwrap();
            db.execute("INSERT OR REPLACE INTO receiver VALUES (1, 99999999999999, 'old-start')", []).unwrap();
            drop(db);
            let (c3, _o3, e3) = run_rust_hook(
                &env_pairs,
                &[],
                Some(&json!({ "session_id": desktop.thread_id, "cwd": root_str, "hook_event_name": "SessionEnd" })),
            )
            .await;
            assert_eq!(c3, 1);
            assert!(
                e3.contains("The \"pid\" argument must be of type number. Received type number (99999999999999)"),
                "R2: expected Bun >32-bit pid error, got: {e3:?}"
            );

            desktop.close();
        });
    }

    pub fn test_p9_revive_sweep_leaves_no_zombie_and_waits_on_stdin_eof() {
        fn has_zombie_child(parent_pid: u32) -> bool {
            let Ok(entries) = asb_core::folder::read_dir_sorted("/proc") else {
                return false;
            };
            for s in entries {
                if !s.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let Ok(stat) = fs::read_to_string(format!("/proc/{s}/stat")) else {
                    continue;
                };
                let Some(after) = stat.rsplit(") ").next() else { continue };
                let mut fields = after.split(' ');
                let state = fields.next().unwrap_or("");
                let ppid = fields.next().and_then(|p| p.parse::<u32>().ok()).unwrap_or(0);
                if ppid == parent_pid && state == "Z" {
                    return true;
                }
            }
            false
        }

        run_local(async {
            let exe = asb_core::program::own_program().unwrap();

            // 1. After the 1 s revive sweep completes, codex-mcp must reap it immediately (0 zombies).
            {
                let root = temp_dir("p9-no-zombie-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let marker = format!("{root_str}/sweep-done");
                make_dir(&config_dir);

                let mut child = Command::new(exe)
                    .arg(CODEX_MCP_COMMAND)
                    .env_clear()
                    .env("PATH", std::env::var("PATH").unwrap_or_default())
                    .env("CODEX_HOME", &root_str)
                    .env("CLAUDE_CONFIG_DIR", &config_dir)
                    .env("XDG_RUNTIME_DIR", &root_str)
                    .env("ASB_TEST_REVIVE_MARKER", &marker)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                let mcp_pid = child.id().unwrap();
                let stdin = child.stdin.take().unwrap();

                until(|| Path::new(&marker).exists().then_some(())).await;
                sleep(Duration::from_millis(120)).await;
                assert!(!has_zombie_child(mcp_pid), "P9: codex-mcp left a zombie --revive child");

                drop(stdin);
                let status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await.unwrap().unwrap();
                assert_eq!(status.code(), Some(0));
            }

            // 2. When stdin closes while a slow revive sweep is running, codex-mcp waits for the sweep to finish.
            {
                let root = temp_dir("p9-wait-eof-");
                let root_str = path_str(root.path());
                let config_dir = format!("{root_str}/claude");
                let started_marker = format!("{root_str}/sweep-started");
                let done_marker = format!("{root_str}/sweep-done");
                make_dir(&config_dir);

                let mut child = Command::new(exe)
                    .arg(CODEX_MCP_COMMAND)
                    .env_clear()
                    .env("PATH", std::env::var("PATH").unwrap_or_default())
                    .env("CODEX_HOME", &root_str)
                    .env("CLAUDE_CONFIG_DIR", &config_dir)
                    .env("XDG_RUNTIME_DIR", &root_str)
                    .env("ASB_TEST_REVIVE_STARTED", &started_marker)
                    .env("ASB_TEST_REVIVE_MARKER", &done_marker)
                    .env("ASB_TEST_SLOW_REVIVE_MS", "500")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                let stdin = child.stdin.take().unwrap();

                until(|| Path::new(&started_marker).exists().then_some(())).await;
                assert!(!Path::new(&done_marker).exists(), "slow revive finished too early");
                let eof_at = Instant::now();
                drop(stdin);
                let status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await.unwrap().unwrap();
                assert_eq!(status.code(), Some(0));
                assert!(Path::new(&done_marker).exists(), "P9: codex-mcp exited before running sweep finished");
                assert!(
                    eof_at.elapsed() >= Duration::from_millis(250),
                    "P9: codex-mcp exited too fast on EOF while sweep ran: {:?}",
                    eof_at.elapsed()
                );
            }
        });
    }
}

#[cfg(windows)]
mod windows_tests {
    use super::*;

    use std::cell::RefCell;
    use std::process::Stdio;
    use std::rc::Rc;
    use std::time::Instant;

    use asb_bridge::bridge::Bridge;
    use asb_bridge::codex_hook::CODEX_HOOK_RECEIVE_FLAG;
    use asb_bridge::host::Target;
    use asb_bridge::peer::peers;
    use asb_bridge::platform::CODEX_PIPE;
    use asb_core::process::pid_alive;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use tokio::process::Command;
    use tokio::task::{JoinHandle, spawn_local};

    fn frame_bytes(val: &Value) -> Vec<u8> {
        let body = js::stringify(val);
        let mut out = Vec::with_capacity(4 + body.len());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body.as_bytes());
        out
    }

    async fn serve_windows_desktop_conn(mut pipe: NamedPipeServer, cwd: String) {
        let mut buf = Vec::<u8>::new();
        let mut tmp = [0u8; 4096];
        while let Ok(n) = pipe.read(&mut tmp).await {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            while buf.len() >= 4 {
                let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
                if buf.len() < 4 + len {
                    break;
                }
                let body = buf[4..4 + len].to_vec();
                buf.drain(..4 + len);
                let Ok(req) = js::parse(&String::from_utf8_lossy(&body)) else { break };
                let method = req["method"].as_str().unwrap_or("");
                if method == "thread-stream-following-changed" {
                    if req["params"]["following"] != json!(true) {
                        continue;
                    }
                    let cid = req["params"]["conversationId"].as_str().unwrap_or("");
                    let snap = frame_bytes(&json!({
                        "type": "broadcast",
                        "sourceClientId": "owner",
                        "method": "thread-stream-state-changed",
                        "version": 11,
                        "params": {
                            "conversationId": cid,
                            "change": {
                                "type": "snapshot",
                                "conversationState": {
                                    "cwd": cwd,
                                    "threadRuntimeStatus": { "type": "idle" },
                                    "currentPermissions": { "approvalPolicy": "on-request" }
                                }
                            }
                        }
                    }));
                    if pipe.write_all(&snap).await.is_err() {
                        return;
                    }
                    continue;
                }
                let reply = frame_bytes(&json!({
                    "type": "response",
                    "requestId": req["requestId"],
                    "handledByClientId": "owner",
                    "resultType": "success",
                    "result": if method == "initialize" {
                        json!({ "clientId": random_uuid() })
                    } else {
                        json!({ "supportsUntrustedAppInput": true })
                    }
                }));
                if pipe.write_all(&reply).await.is_err() {
                    return;
                }
            }
        }
    }

    struct FakeWindowsDesktop {
        accept: JoinHandle<()>,
    }

    impl FakeWindowsDesktop {
        fn start(cwd: String) -> Self {
            let first = ServerOptions::new()
                .first_pipe_instance(true)
                .create(CODEX_PIPE)
                .expect("bind fake Windows Codex Desktop pipe");
            let accept = spawn_local(async move {
                let mut current = first;
                loop {
                    if current.connect().await.is_err() {
                        break;
                    }
                    let next = match ServerOptions::new().create(CODEX_PIPE) {
                        Ok(p) => p,
                        Err(_) => break,
                    };
                    let conn = std::mem::replace(&mut current, next);
                    let cwd_c = cwd.clone();
                    spawn_local(serve_windows_desktop_conn(conn, cwd_c));
                }
            });
            Self { accept }
        }

        fn close(self) {
            self.accept.abort();
        }
    }

    async fn run_win_hook(env_pairs: &[(&str, &str)], args: &[&str], payload: &[u8]) -> (Option<i32>, String, String) {
        let exe = std::env::current_exe().unwrap();
        let mut cmd = Command::new(exe);
        cmd.arg(CODEX_HOOK_COMMAND).args(args);
        for (k, v) in env_pairs {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(payload).await;
        drop(stdin);
        let out = tokio::time::timeout(Duration::from_secs(15), child.wait_with_output())
            .await
            .expect("hook process did not close output in time (detached receiver held stdout/stderr?)")
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// Windows real-process lifecycle (SessionStart, {"ready":true}, detached hook output closes while
    /// receiver stays alive, SessionEnd stops receiver and removes its files, A1 and A5).
    pub fn test_windows_hook_start_ready_detached_output_and_session_end() {
        run_local(async {
            let root = temp_dir("asb-win-hook-");
            let root_str = path_str(root.path());
            let codex_home = format!("{root_str}/codex");
            let config_dir = format!("{root_str}/claude");
            let state_dir = format!("{codex_home}/plugin-state/asb-bridge");
            make_dir(&config_dir);

            let desktop = FakeWindowsDesktop::start(root_str.clone());
            let env_pairs = [("CODEX_HOME", codex_home.as_str()), ("CLAUDE_CONFIG_DIR", config_dir.as_str())];

            // 1. SessionStart starts detached receiver; hook exits 0 and closes stdout/stderr while receiver lives.
            let tid1 = random_uuid();
            let start_bytes = js::stringify(&json!({
                "session_id": tid1, "cwd": root_str, "hook_event_name": "SessionStart"
            }));
            let t0 = Instant::now();
            let (code, out, err) = run_win_hook(&env_pairs, &[], start_bytes.as_bytes()).await;
            assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "", ""));
            assert!(t0.elapsed() < Duration::from_secs(10), "hook output should close immediately after ready");

            let rows = peers(&config_dir).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].session_id, tid1);
            let pid1 = rows[0].pid;
            assert!(pid_alive(pid1));

            // 2. Direct --receive emits {"ready":true}\n and closes its stdout while continuing to run.
            let tid2 = random_uuid();
            let prep = Bridge::open_codex(&tid2, &config_dir, &state_dir, CODEX_PIPE, None, None).unwrap();
            prep.set_target(&Target::desktop(CODEX_PIPE)).unwrap();
            let gen2 = prep.begin_session(None).unwrap().unwrap();
            drop(prep);

            let exe = std::env::current_exe().unwrap();
            let mut rx_child = Command::new(exe)
                .arg(CODEX_HOOK_COMMAND)
                .arg(CODEX_HOOK_RECEIVE_FLAG)
                .env("CODEX_HOME", &codex_home)
                .env("CLAUDE_CONFIG_DIR", &config_dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut rx_stdin = rx_child.stdin.take().unwrap();
            rx_stdin
                .write_all(
                    (js::stringify(&json!({
                        "session_id": tid2, "cwd": root_str, "hook_event_name": "SessionStart", "generation": gen2
                    })) + "\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            rx_stdin.flush().await.unwrap();
            let mut rx_lines = BufReader::new(rx_child.stdout.take().unwrap()).lines();
            let ready_line =
                tokio::time::timeout(Duration::from_secs(10), rx_lines.next_line()).await.unwrap().unwrap().unwrap();
            assert_eq!(js::parse(&ready_line).unwrap()["ready"], json!(true));
            // Stdout closes right after {"ready":true}\n while the receiver lives.
            let eof = tokio::time::timeout(Duration::from_secs(5), rx_lines.next_line()).await.unwrap().unwrap();
            assert!(eof.is_none());
            drop(rx_stdin);
            let pid2 = rx_child.id().unwrap();
            assert!(pid_alive(pid2));

            // 3. SessionEnd stops both receivers and cleans up their files.
            for tid in [&tid1, &tid2] {
                let end_bytes = js::stringify(&json!({
                    "session_id": tid, "cwd": root_str, "hook_event_name": "SessionEnd"
                }));
                let (c, o, e) = run_win_hook(&env_pairs, &[], end_bytes.as_bytes()).await;
                assert_eq!((c, o.as_str(), e.as_str()), (Some(0), "", ""));
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), rx_child.wait()).await;
            assert!(peers(&config_dir).unwrap().is_empty());
            assert!(!pid_alive(pid1));
            assert!(!pid_alive(pid2));

            // 4. A5 on Windows: BOM + bad UTF-8 stdin succeeds on SessionStart, then SessionEnd cleans up.
            let tid3 = random_uuid();
            let mut raw = vec![0xef, 0xbb, 0xbf];
            raw.extend_from_slice(
                format!(
                    "{{\"session_id\":\"{tid3}\",\"cwd\":{},\"hook_event_name\":\"SessionStart\",\"extra\":\"",
                    js::stringify(&json!(root_str))
                )
                .as_bytes(),
            );
            raw.extend_from_slice(b"\xff\xfe\"}\n");
            let (c3, o3, e3) = run_win_hook(&env_pairs, &[], &raw).await;
            assert_eq!((c3, o3.as_str(), e3.as_str()), (Some(0), "", ""));
            let end3 = js::stringify(&json!({ "session_id": tid3, "cwd": root_str, "hook_event_name": "SessionEnd" }));
            let (c4, o4, e4) = run_win_hook(&env_pairs, &[], end3.as_bytes()).await;
            assert_eq!((c4, o4.as_str(), e4.as_str()), (Some(0), "", ""));

            // 5. A1 on Windows: state folder is a file -> receiver exits 1 with empty stdout.
            let bad_root = temp_dir("asb-win-a1-");
            let bad_str = path_str(bad_root.path());
            make_dir(&format!("{bad_str}/codex/plugin-state"));
            make_dir(&format!("{bad_str}/claude"));
            fs::write(format!("{bad_str}/codex/plugin-state/asb-bridge"), b"not-a-dir").unwrap();
            let bad_env =
                [("CODEX_HOME", format!("{bad_str}/codex")), ("CLAUDE_CONFIG_DIR", format!("{bad_str}/claude"))];
            let bad_pairs: Vec<(&str, &str)> = bad_env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let ev_a1 = format!(
                "{}\n",
                js::stringify(&json!({
                    "session_id": random_uuid(), "cwd": bad_str, "hook_event_name": "SessionStart", "generation": random_uuid()
                }))
            );
            let (ca1, oa1, ea1) = run_win_hook(&bad_pairs, &[CODEX_HOOK_RECEIVE_FLAG], ev_a1.as_bytes()).await;
            assert_eq!(ca1, Some(1));
            assert!(oa1.is_empty());
            assert!(!ea1.is_empty());

            desktop.close();
        });
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(unix)]
    if args.get(1).map(String::as_str) == Some("--r1-open") {
        start(Runtime::Bun);
        let state_dir = &args[2];
        let config_dir = &args[3];
        let tid = &args[4];
        let code = run_local(async {
            match asb_bridge::bridge::Bridge::open_codex(tid, config_dir, state_dir, "/tmp/unused.sock", None, None) {
                Ok(b) => match b.status() {
                    Ok(_) => {
                        let _ = b.close().await;
                        0
                    }
                    Err(e) => {
                        asb_core::program::log_error(&e.to_string());
                        let _ = b.close().await;
                        1
                    }
                },
                Err(e) => {
                    asb_core::program::log_error(&e.to_string());
                    1
                }
            }
        });
        finish();
        exit(code);
    }
    #[cfg(unix)]
    if args.get(1).map(String::as_str) == Some("--p10-blocked-term") {
        // Deliberately block SIGTERM BEFORE spawning SessionStart so the receiver inherits the blocked mask.
        #[allow(unsafe_code)]
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGTERM);
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        }
        let codex_home = &args[2];
        let config_dir = &args[3];
        let ipc_sock = &args[4];
        let tid = &args[5];
        let exe = asb_core::program::own_program().unwrap();
        for event_name in ["SessionStart", "SessionEnd"] {
            let mut child = std::process::Command::new(exe)
                .arg(CODEX_HOOK_COMMAND)
                .env_clear()
                .env("PATH", std::env::var("PATH").unwrap_or_default())
                .env("CODEX_HOME", codex_home)
                .env("CLAUDE_CONFIG_DIR", config_dir)
                .env("XDG_RUNTIME_DIR", codex_home)
                .env("CLAUDE_CODE_TMPDIR", codex_home)
                .env("CODEX_IPC_SOCKET", ipc_sock)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            {
                use std::io::Write as _;
                let mut stdin = child.stdin.take().unwrap();
                let payload = js::stringify(&serde_json::json!({
                    "session_id": tid, "cwd": codex_home, "hook_event_name": event_name
                }));
                stdin.write_all(payload.as_bytes()).unwrap();
            }
            let out = child.wait_with_output().unwrap();
            if !out.status.success() {
                eprintln!("{event_name} failed: {}", String::from_utf8_lossy(&out.stderr));
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }
    if args.get(1).map(String::as_str) == Some(CODEX_HOOK_COMMAND) {
        start(Runtime::Bun);
        if args.get(2).map(String::as_str) == Some("--receive")
            && std::env::var_os("ASB_TEST_DIE_IMMEDIATELY").is_some()
        {
            exit(1);
        }
        if args.get(2).map(String::as_str) == Some(CODEX_HOOK_REVIVE_FLAG) {
            if let Ok(started_path) = std::env::var("ASB_TEST_REVIVE_STARTED") {
                let _ = std::fs::write(&started_path, "1");
            }
            if let Ok(ms) = std::env::var("ASB_TEST_SLOW_REVIVE_MS")
                .and_then(|s| s.parse::<u64>().map_err(|_| std::env::VarError::NotPresent))
            {
                std::thread::sleep(Duration::from_millis(ms));
            }
            let code = run_local(run_codex_hook_cli(&args[2..]));
            if let Ok(done_path) = std::env::var("ASB_TEST_REVIVE_MARKER") {
                let _ = std::fs::write(&done_path, "1");
            }
            finish();
            exit(code);
        }
        if args.get(2).is_none() && std::env::var_os("ASB_TEST_HOOK_FAIL_FAST").is_some() {
            asb_core::program::log_error("early hook failure stderr");
            finish();
            exit(1);
        }
        let code = run_local(run_codex_hook_cli(&args[2..]));
        finish();
        exit(code);
    }
    if args.get(1).map(String::as_str) == Some(CODEX_MCP_COMMAND) {
        start(Runtime::Bun);
        let code = run_local(run_codex_mcp_cli());
        finish();
        exit(code);
    }

    let mut run_ignored = false;
    let mut include_ignored = false;
    let mut list_only = false;
    let mut filters: Vec<String> = Vec::new();
    for arg in args.iter().skip(1) {
        match arg.as_str() {
            "--ignored" => run_ignored = true,
            "--include-ignored" => include_ignored = true,
            "--list" => list_only = true,
            "--nocapture" | "--exact" | "--show-output" => {}
            a if a.starts_with("--") => {}
            other => filters.push(other.to_owned()),
        }
    }

    type TestCase = (&'static str, bool, fn());
    #[cfg_attr(windows, allow(unused_mut))]
    let mut tests: Vec<TestCase> = vec![
        ("windows_d107_revive_deletes_no_state_file", false, test_windows_d107_revive_deletes_no_state_file),
        ("hook_paths_preserve_empty_env_vars", false, test_hook_paths_preserve_empty_env_vars),
    ];
    #[cfg(unix)]
    {
        tests.extend([
            (
                "hook_lifecycle_resume_sigkill_disconnect_and_race",
                false,
                unix_tests::test_hook_lifecycle_resume_sigkill_disconnect_and_race as fn(),
            ),
            (
                "hook_killed_before_ready_leaves_no_process_and_no_file",
                false,
                unix_tests::test_hook_killed_before_ready_leaves_no_process_and_no_file as fn(),
            ),
            (
                "session_end_running_and_stopped_sends_one_exited_and_one_expired_notice",
                false,
                unix_tests::test_session_end_running_and_stopped_sends_one_exited_and_one_expired_notice as fn(),
            ),
            (
                "socket_directory_folder_selection_and_long_path_fallback",
                false,
                unix_tests::test_socket_directory_folder_selection_and_long_path_fallback as fn(),
            ),
            (
                "session_start_over_stale_receiver_row",
                false,
                unix_tests::test_session_start_over_stale_receiver_row as fn(),
            ),
            (
                "cli_app_server_session_registers_withdraws_and_revives",
                false,
                unix_tests::test_cli_app_server_session_registers_withdraws_and_revives as fn(),
            ),
            (
                "revive_restart_and_concurrent_starters",
                false,
                unix_tests::test_revive_restart_and_concurrent_starters as fn(),
            ),
            (
                "revive_loaded_list_mixed_pruning_burst_and_stalled_probes",
                false,
                unix_tests::test_revive_loaded_list_mixed_pruning_burst_and_stalled_probes as fn(),
            ),
            (
                "receiver_rejects_bad_generation_after_socket_dir",
                false,
                unix_tests::test_receiver_rejects_bad_generation_after_socket_dir as fn(),
            ),
            (
                "receiver_state_update_failure_exits_app_server_and_closes_desktop",
                false,
                unix_tests::test_receiver_state_update_failure_exits_app_server_and_closes_desktop as fn(),
            ),
            ("hook_receiver_and_sweep_errors", false, unix_tests::test_hook_receiver_and_sweep_errors as fn()),
            (
                "mcp_with_a_full_stdout_and_an_early_hook_end",
                false,
                unix_tests::test_mcp_with_a_full_stdout_and_an_early_hook_end as fn(),
            ),
            (
                "codex_mcp_real_process_tools_and_revive_timers",
                false,
                unix_tests::test_codex_mcp_real_process_tools_and_revive_timers as fn(),
            ),
            (
                "r1_concurrent_state_open_40_times_and_readonly_0400",
                false,
                unix_tests::test_r1_concurrent_state_open_40_times_and_readonly_0400 as fn(),
            ),
            (
                "p6_failed_receiver_start_reports_real_error_and_does_not_hold_shutdown",
                false,
                unix_tests::test_p6_failed_receiver_start_reports_real_error_and_does_not_hold_shutdown as fn(),
            ),
            (
                "p10_blocked_sigterm_in_parent_and_r2_negative_or_huge_pid",
                false,
                unix_tests::test_p10_blocked_sigterm_in_parent_and_r2_negative_or_huge_pid as fn(),
            ),
            (
                "p9_revive_sweep_leaves_no_zombie_and_waits_on_stdin_eof",
                false,
                unix_tests::test_p9_revive_sweep_leaves_no_zombie_and_waits_on_stdin_eof as fn(),
            ),
            (
                "cross_version_interop_with_0_15_8_bundle",
                true,
                unix_tests::test_cross_version_interop_with_0_15_8_bundle as fn(),
            ),
        ]);
    }
    #[cfg(windows)]
    {
        tests.extend([(
            "windows_hook_start_ready_detached_output_and_session_end",
            false,
            windows_tests::test_windows_hook_start_ready_detached_output_and_session_end as fn(),
        )]);
    }

    let selected: Vec<&TestCase> = tests
        .iter()
        .filter(|(name, ignored, _)| {
            let mode_ok = if run_ignored {
                *ignored
            } else if include_ignored {
                true
            } else {
                !*ignored
            };
            let filter_ok = filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str()));
            mode_ok && filter_ok
        })
        .collect();

    if list_only {
        for (name, _, _) in selected {
            println!("{name}: test");
        }
        return;
    }

    let mut passed = 0usize;
    for (name, _, func) in selected {
        print!("test {name} ... ");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        func();
        println!("ok");
        passed += 1;
    }
    println!("\ntest result: ok. {passed} passed; 0 failed");
}
