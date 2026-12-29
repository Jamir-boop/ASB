//! Step 1 two-way seeded differential oracles against baseline 1.26.0 `desktop.ts`,
//! `app-server.ts`, and `codex.ts` under Bun (500 sequences x 2 seeds for each transport).
//!
//! Run with:
//! `ASB_BASELINE=/path/to/baseline-1.26 rcargo test --offline -p asb-bridge --test baseline codex_oracle -- --ignored`

use std::cell::{Cell, RefCell};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::process::Stdio;
use std::rc::Rc;
use std::time::Duration;

use asb_bridge::app_server::{AppServer, AppServerError, WaitForQuestion, loaded_app_server_threads, with_app_server};
use asb_bridge::codex::{discover_target, watch_codex};
use asb_bridge::codex_ipc::{
    deliver_to_desktop, read_desktop_cwd, read_desktop_inputs, read_desktop_runtime, watch_desktop,
};
use asb_bridge::delivery::peer_header;
use asb_bridge::host::{DeliveryError, LatestInput, Runtime, Target};
use asb_core::js::{self, Lossless};
use asb_core::platform::Platform;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, Interest, Lines};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, spawn_local};
use tokio::time::sleep;
use tungstenite::{Error as WsError, Message, WebSocket, protocol::WebSocketConfig};

use crate::support::{accept_ws_unix, make_dir, run, temporary, text};

struct Rng(u32);

impl Rng {
    fn next_u32(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        t ^ (t >> 14)
    }

    fn below(&mut self, max: usize) -> usize {
        (self.next_u32() as usize) % max
    }

    fn uuid(&mut self) -> String {
        let a = self.next_u32();
        let b = (self.next_u32() & 0xffff_0fff) | 0x0000_4000;
        let c = (self.next_u32() & 0x3fff_ffff) | 0x8000_0000;
        let d = self.next_u32();
        format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:04x}{:08x}",
            a,
            (b >> 16) & 0xffff,
            b & 0xffff,
            (c >> 16) & 0xffff,
            c & 0xffff,
            d
        )
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

struct TsPeer {
    _child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    stderr_path: String,
}

impl TsPeer {
    async fn start(root: &str) -> Self {
        assert!(std::env::var_os("ASB_BASELINE").is_some(), "set ASB_BASELINE");
        let stderr_path = format!("{root}/ts-codex-peer.stderr");
        let stderr_file = File::create(&stderr_path).unwrap();
        let mut cmd = Command::new("bun");
        cmd.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex-transport-peer.mjs"))
            .env("HOME", root)
            .env("CODEX_HOME", format!("{root}/.codex"))
            .env("XDG_STATE_HOME", format!("{root}/xdg-state"))
            .env("XDG_RUNTIME_DIR", format!("{root}/xdg-run"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_file));
        let mut child = cmd.spawn().expect("spawn bun codex-transport-peer.mjs");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        Self { _child: child, stdin, stdout, stderr_path }
    }

    async fn call(&mut self, payload: &Value) -> Value {
        let mut line = js::stringify(payload);
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
        match self.stdout.next_line().await.unwrap() {
            Some(resp) => js::parse(&resp).unwrap_or_else(|e| panic!("bad JSON from TS peer: {e}: {resp}")),
            None => {
                let stderr = fs::read_to_string(&self.stderr_path).unwrap_or_default();
                panic!("TS peer exited unexpectedly; stderr:\n{stderr}");
            }
        }
    }

    async fn quit(mut self) {
        let _ = self.call(&json!({ "cmd": "quit" })).await;
    }
}

fn norm_runtime(rt: &Runtime) -> Value {
    json!({ "status": rt.status, "mode": rt.mode, "approval": rt.approval })
}

fn delivery_err_shape(err: &DeliveryError) -> Value {
    match err {
        DeliveryError::Refused(r) => json!({ "kind": "refused", "message": r.0, "code": Value::Null }),
        DeliveryError::Failed(e) => {
            let code = match e.kind() {
                ErrorKind::NotFound => Some("ENOENT"),
                ErrorKind::ConnectionRefused => Some("ECONNREFUSED"),
                ErrorKind::ConnectionReset => Some("ECONNRESET"),
                ErrorKind::BrokenPipe => Some("EPIPE"),
                _ => None,
            };
            json!({ "kind": "error", "message": e.to_string(), "code": code })
        }
    }
}

fn app_err_shape(err: &AppServerError) -> Value {
    let kind = match err {
        AppServerError::Refused(_) => "refused",
        AppServerError::ThreadUnavailable(_) => "thread_unavailable",
        AppServerError::Disconnected(_) => "disconnected",
        AppServerError::Coded { .. } | AppServerError::Io(_) => "error",
    };
    json!({ "kind": kind, "message": err.to_string(), "code": err.code() })
}

fn io_err_shape(err: &io::Error) -> Value {
    let code = match err.kind() {
        ErrorKind::NotFound => Some("ENOENT"),
        ErrorKind::ConnectionRefused => Some("ECONNREFUSED"),
        ErrorKind::ConnectionReset => Some("ECONNRESET"),
        ErrorKind::BrokenPipe => Some("EPIPE"),
        _ => None,
    };
    json!({ "kind": "error", "message": err.to_string(), "code": code })
}

// ============================================================================
// Desktop IPC 2-way seeded oracle (500 sequences x 2 seeds)
// ============================================================================

#[derive(Clone)]
enum DesktopSubMode {
    Turn(String),
    TurnId(String),
    Refused(Option<String>),
    Malformed,
    DropAck,
    SteerEndedThenIdle(String),
    SteerEndedStillActive,
    SteerEndedTwice,
    BadAccepted,
}

#[derive(Clone)]
enum DesktopBadFrame {
    None,
    ZeroWithTrailing,
    TooLarge,
    BadJsonWithTrailing,
    BadSnapshot,
    OwnThreadVersion12,
}

#[derive(Clone)]
struct DesktopScenario {
    op: &'static str,
    thread_id: String,
    call_thread_id: String,
    message_id: String,
    text: String,
    timeout_ms: Option<u64>,
    cwd: String,
    status_type: String,
    active_flags: Option<Vec<String>>,
    permissions: Option<Value>,
    supports_untrusted: bool,
    owner_id: String,
    turns: Value,
    turn_history: Option<Value>,
    chunk_split: usize,
    inject_discovery: bool,
    bad_frame: DesktopBadFrame,
    sub_mode: DesktopSubMode,
    stall_at: Option<String>,
    watch_patches: Vec<Value>,
    watch_after_status: String,
    watch_after_flags: Option<Vec<String>>,
    watch_after_perms: Option<Value>,
    watch_close_on_second_follow: bool,
}

struct DesktopServerState {
    scenario: Option<DesktopScenario>,
    status_type: String,
    active_flags: Option<Vec<String>>,
    permissions: Option<Value>,
    follow_count: usize,
    steer_attempts: usize,
    client_frames: Vec<Value>,
}

struct OracleDesktopServer {
    path: String,
    state: Rc<RefCell<DesktopServerState>>,
    accept: JoinHandle<()>,
}

impl OracleDesktopServer {
    async fn start(root: &str) -> Self {
        let dir = format!("{root}/ipc");
        make_dir(&dir);
        let path = format!("{dir}/ipc.sock");
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let state = Rc::new(RefCell::new(DesktopServerState {
            scenario: None,
            status_type: "idle".into(),
            active_flags: None,
            permissions: None,
            follow_count: 0,
            steer_attempts: 0,
            client_frames: Vec::new(),
        }));
        let st = Rc::clone(&state);
        let accept = spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let st = Rc::clone(&st);
                spawn_local(async move {
                    serve_desktop_oracle_conn(stream, st).await;
                });
            }
        });
        Self { path, state, accept }
    }

    fn reset(&self, scenario: &DesktopScenario) {
        let mut st = self.state.borrow_mut();
        st.scenario = Some(scenario.clone());
        st.status_type = scenario.status_type.clone();
        st.active_flags = scenario.active_flags.clone();
        st.permissions = scenario.permissions.clone();
        st.follow_count = 0;
        st.steer_attempts = 0;
        st.client_frames.clear();
    }

    fn take_frames(&self) -> Vec<Value> {
        let raw = std::mem::take(&mut self.state.borrow_mut().client_frames);
        raw.into_iter().map(normalize_desktop_frame).collect()
    }
}

impl Drop for OracleDesktopServer {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

fn normalize_desktop_frame(mut frame: Value) -> Value {
    if frame.get("type").and_then(Value::as_str) == Some("request") && frame.get("requestId").is_some() {
        frame["requestId"] = json!("<REQ_ID>");
    }
    if let Some(rm) = frame.get_mut("params").and_then(|p| p.get_mut("restoreMessage"))
        && rm.get("createdAt").is_some()
    {
        rm["createdAt"] = json!(0);
    }
    frame
}

fn frame_desktop_bytes(val: &Value) -> Vec<u8> {
    let body = js::stringify(val);
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body.as_bytes());
    out
}

async fn write_chunked(stream: &mut UnixStream, bytes: &[u8], split: usize) -> io::Result<()> {
    if split == 0 || split >= bytes.len() {
        return stream.write_all(bytes).await;
    }
    for chunk in bytes.chunks(split) {
        stream.write_all(chunk).await?;
    }
    Ok(())
}

async fn serve_desktop_oracle_conn(mut stream: UnixStream, state: Rc<RefCell<DesktopServerState>>) {
    let mut buf = Vec::<u8>::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = match stream.read(&mut tmp).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
        while buf.len() >= 4 {
            let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
            if buf.len() < 4 + len {
                break;
            }
            let body = buf[4..4 + len].to_vec();
            buf.drain(..4 + len);
            let Ok(packet) = js::parse(&String::from_utf8_lossy(&body)) else { return };
            let scenario = {
                let mut st = state.borrow_mut();
                st.client_frames.push(packet.clone());
                st.scenario.clone()
            };
            let Some(sc) = scenario else { return };
            let ptype = packet["type"].as_str().unwrap_or("");
            let method = packet["method"].as_str().unwrap_or("");
            let req_id = packet["requestId"].as_str().unwrap_or("").to_owned();
            if sc.stall_at.as_deref() == Some(method) {
                continue;
            }
            if ptype == "request" && method == "initialize" {
                if sc.inject_discovery {
                    let disc =
                        frame_desktop_bytes(&json!({ "type": "client-discovery-request", "requestId": "disc-0" }));
                    if write_chunked(&mut stream, &disc, sc.chunk_split).await.is_err() {
                        return;
                    }
                }
                let reply = frame_desktop_bytes(&json!({
                    "type": "response", "requestId": req_id, "resultType": "success",
                    "result": { "clientId": "client-1" }
                }));
                if write_chunked(&mut stream, &reply, sc.chunk_split).await.is_err() {
                    return;
                }
            } else if ptype == "request" && method == "thread-owner-discovery" {
                let reply = frame_desktop_bytes(&json!({
                    "type": "response", "requestId": req_id, "resultType": "success",
                    "handledByClientId": sc.owner_id,
                    "result": { "supportsUntrustedAppInput": sc.supports_untrusted }
                }));
                if write_chunked(&mut stream, &reply, sc.chunk_split).await.is_err() {
                    return;
                }
            } else if ptype == "broadcast" && method == "thread-stream-following-changed" {
                if packet["params"]["following"] != json!(true) {
                    continue;
                }
                let follow_idx = {
                    let mut st = state.borrow_mut();
                    st.follow_count += 1;
                    st.follow_count
                };
                // On first follow, optionally send bad frame tests or foreign/non-owner noise before snapshot.
                if follow_idx == 1 {
                    match &sc.bad_frame {
                        DesktopBadFrame::ZeroWithTrailing => {
                            let mut bad = 0u32.to_le_bytes().to_vec();
                            bad.extend_from_slice(&frame_desktop_bytes(&json!({
                                "type": "client-discovery-request", "requestId": "after-zero"
                            })));
                            let _ = stream.write_all(&bad).await;
                            return;
                        }
                        DesktopBadFrame::TooLarge => {
                            let over = (256u32 * 1024 * 1024 + 1).to_le_bytes();
                            let _ = stream.write_all(&over).await;
                            return;
                        }
                        DesktopBadFrame::BadJsonWithTrailing => {
                            let mut bad = Vec::new();
                            let raw = b"{not-json";
                            bad.extend_from_slice(&(raw.len() as u32).to_le_bytes());
                            bad.extend_from_slice(raw);
                            bad.extend_from_slice(&frame_desktop_bytes(&json!({
                                "type": "client-discovery-request", "requestId": "after-bad-json"
                            })));
                            let _ = stream.write_all(&bad).await;
                            return;
                        }
                        DesktopBadFrame::BadSnapshot => {
                            let bad_snap = frame_desktop_bytes(&json!({
                                "type": "broadcast", "sourceClientId": sc.owner_id,
                                "method": "thread-stream-state-changed", "version": 11,
                                "params": { "conversationId": sc.thread_id, "change": { "type": "snapshot", "conversationState": { "cwd": "" } } }
                            }));
                            let _ = write_chunked(&mut stream, &bad_snap, sc.chunk_split).await;
                            return;
                        }
                        DesktopBadFrame::OwnThreadVersion12 => {
                            let v12 = frame_desktop_bytes(&json!({
                                "type": "broadcast", "sourceClientId": sc.owner_id,
                                "method": "thread-stream-state-changed", "version": 12,
                                "params": { "conversationId": sc.thread_id, "change": { "type": "snapshot" } }
                            }));
                            let _ = write_chunked(&mut stream, &v12, sc.chunk_split).await;
                            return;
                        }
                        DesktopBadFrame::None => {}
                    }
                    // Always inject harmless foreign-thread v12 and non-owner v12 noise on odd sequences.
                    if sc.inject_discovery {
                        let noise1 = frame_desktop_bytes(&json!({
                            "type": "broadcast", "sourceClientId": sc.owner_id,
                            "method": "thread-stream-state-changed", "version": 12,
                            "params": { "conversationId": "foreign-thread-id", "change": { "type": "snapshot" } }
                        }));
                        let noise2 = frame_desktop_bytes(&json!({
                            "type": "broadcast", "sourceClientId": "other-client",
                            "method": "thread-stream-state-changed", "version": 12,
                            "params": { "conversationId": sc.thread_id, "change": { "type": "snapshot" } }
                        }));
                        let _ = write_chunked(&mut stream, &noise1, sc.chunk_split).await;
                        let _ = write_chunked(&mut stream, &noise2, sc.chunk_split).await;
                    }
                }
                let snap = {
                    let st = state.borrow();
                    let mut rs = json!({ "type": st.status_type });
                    if let Some(flags) = &st.active_flags {
                        rs["activeFlags"] = json!(flags);
                    }
                    let mut conv = json!({ "cwd": sc.cwd, "threadRuntimeStatus": rs, "turns": sc.turns });
                    if let Some(th) = &sc.turn_history {
                        conv["turnHistory"] = th.clone();
                    }
                    if let Some(perms) = &st.permissions {
                        conv["currentPermissions"] = perms.clone();
                    }
                    json!({
                        "type": "broadcast", "sourceClientId": sc.owner_id,
                        "method": "thread-stream-state-changed", "version": 11,
                        "params": { "conversationId": sc.thread_id, "change": { "type": "snapshot", "conversationState": conv } }
                    })
                };
                if write_chunked(&mut stream, &frame_desktop_bytes(&snap), sc.chunk_split).await.is_err() {
                    return;
                }
                if sc.op == "watch" && follow_idx == 1 && !sc.watch_patches.is_empty() {
                    // Yield briefly so the initial snapshot and subsequent patches arrive as separate frames.
                    sleep(Duration::from_millis(5)).await;
                    // Mutate server state for the upcoming refresh snapshot, then send scripted patches.
                    {
                        let mut st = state.borrow_mut();
                        st.status_type = sc.watch_after_status.clone();
                        st.active_flags = sc.watch_after_flags.clone();
                        st.permissions = sc.watch_after_perms.clone();
                    }
                    for patch_pkt in &sc.watch_patches {
                        let _ = write_chunked(&mut stream, &frame_desktop_bytes(patch_pkt), sc.chunk_split).await;
                    }
                } else if sc.op == "watch" && follow_idx >= 2 && sc.watch_close_on_second_follow {
                    let _ = stream.shutdown().await;
                    return;
                }
            } else if ptype == "request"
                && (method == "thread-follower-start-turn" || method == "thread-follower-steer-turn")
            {
                let attempt = {
                    let mut st = state.borrow_mut();
                    st.steer_attempts += 1;
                    st.steer_attempts
                };
                match &sc.sub_mode {
                    DesktopSubMode::Turn(tid) => {
                        let reply = frame_desktop_bytes(&json!({
                            "type": "response", "requestId": req_id, "resultType": "success",
                            "result": { "result": { "turn": { "id": tid } } }
                        }));
                        let _ = write_chunked(&mut stream, &reply, sc.chunk_split).await;
                    }
                    DesktopSubMode::TurnId(tid) => {
                        let reply = frame_desktop_bytes(&json!({
                            "type": "response", "requestId": req_id, "resultType": "success",
                            "result": { "result": { "turnId": tid } }
                        }));
                        let _ = write_chunked(&mut stream, &reply, sc.chunk_split).await;
                    }
                    DesktopSubMode::Refused(msg) => {
                        let mut p = json!({ "type": "response", "requestId": req_id, "resultType": "error" });
                        if let Some(m) = msg {
                            p["error"] = json!(m);
                        }
                        let _ = write_chunked(&mut stream, &frame_desktop_bytes(&p), sc.chunk_split).await;
                    }
                    DesktopSubMode::Malformed => {
                        let p = json!({ "type": "response", "requestId": req_id, "error": "Malformed" });
                        let _ = write_chunked(&mut stream, &frame_desktop_bytes(&p), sc.chunk_split).await;
                    }
                    DesktopSubMode::DropAck => {
                        return;
                    }
                    DesktopSubMode::SteerEndedThenIdle(tid) => {
                        if attempt == 1 && method == "thread-follower-steer-turn" {
                            state.borrow_mut().status_type = "idle".into();
                            let p = json!({
                                "type": "response", "requestId": req_id, "resultType": "error",
                                "error": format!("Cannot steer conversation {} because its active turn already ended", sc.thread_id)
                            });
                            let _ = write_chunked(&mut stream, &frame_desktop_bytes(&p), sc.chunk_split).await;
                        } else {
                            let p = json!({
                                "type": "response", "requestId": req_id, "resultType": "success",
                                "result": { "result": { "turn": { "id": tid } } }
                            });
                            let _ = write_chunked(&mut stream, &frame_desktop_bytes(&p), sc.chunk_split).await;
                        }
                    }
                    DesktopSubMode::SteerEndedStillActive => {
                        if attempt == 1 {
                            let p = json!({
                                "type": "response", "requestId": req_id, "resultType": "error",
                                "error": format!("Cannot steer conversation {} because its active turn already ended", sc.thread_id)
                            });
                            let _ = write_chunked(&mut stream, &frame_desktop_bytes(&p), sc.chunk_split).await;
                        } else {
                            let p = json!({
                                "type": "response", "requestId": req_id, "resultType": "error",
                                "error": "Still rejected on second try"
                            });
                            let _ = write_chunked(&mut stream, &frame_desktop_bytes(&p), sc.chunk_split).await;
                        }
                    }
                    DesktopSubMode::SteerEndedTwice => {
                        let p = json!({
                            "type": "response", "requestId": req_id, "resultType": "error",
                            "error": format!("Cannot steer conversation {} because its active turn already ended", sc.thread_id)
                        });
                        let _ = write_chunked(&mut stream, &frame_desktop_bytes(&p), sc.chunk_split).await;
                    }
                    DesktopSubMode::BadAccepted => {
                        let p = json!({
                            "type": "response", "requestId": req_id, "resultType": "success",
                            "result": { "result": { "turnId": "not-a-uuid" } }
                        });
                        let _ = write_chunked(&mut stream, &frame_desktop_bytes(&p), sc.chunk_split).await;
                    }
                }
            }
        }
    }
}

fn random_permissions(rng: &mut Rng) -> Option<Value> {
    match rng.below(10) {
        0 => None,
        1 => Some(json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "dangerFullAccess" } })),
        2 => Some(json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "workspaceWrite" } })),
        3 => Some(json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "readOnly" } })),
        4 => Some(json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "externalSandbox" } })),
        5 => Some(json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "customBox" } })),
        6 => Some(json!({ "approvalPolicy": "never" })),
        7 => Some(json!({ "approvalPolicy": "on-request", "sandboxPolicy": { "type": "dangerFullAccess" } })),
        8 => Some(json!({ "approvalPolicy": "untrusted" })),
        _ => Some(
            json!({ "approvalPolicy": { "reject": { "sandbox_approval": true } }, "sandboxPolicy": { "type": "dangerFullAccess" } }),
        ),
    }
}

fn gen_desktop_scenario(rng: &mut Rng, cwd: &str) -> DesktopScenario {
    let thread_id = rng.uuid();
    let op = *rng.pick(&["runtime", "cwd", "inputs", "deliver", "watch"]);
    let status_type = (*rng.pick(&["idle", "active", "notLoaded", "interrupted"])).to_owned();
    let active_flags = match rng.below(4) {
        0 => None,
        1 => Some(vec![]),
        2 => Some(vec!["waitingOnApproval".into()]),
        _ => Some(vec!["waitingOnUserInput".into()]),
    };
    let permissions = random_permissions(rng);
    let supports_untrusted = rng.below(20) != 0;
    let owner_id = if rng.below(25) == 0 { String::new() } else { "owner-1".into() };
    let chunk_split = *rng.pick(&[0usize, 0, 1, 7, 31]);
    let inject_discovery = rng.below(3) == 0;

    let bad_frame = match rng.below(16) {
        0 => DesktopBadFrame::ZeroWithTrailing,
        1 => DesktopBadFrame::TooLarge,
        2 => DesktopBadFrame::BadJsonWithTrailing,
        3 => DesktopBadFrame::BadSnapshot,
        4 => DesktopBadFrame::OwnThreadVersion12,
        _ => DesktopBadFrame::None,
    };

    let (turns, turn_history) = match rng.below(5) {
        0 => (json!([]), None),
        1 => {
            let u = rng.uuid();
            let c = rng.uuid();
            (json!([{ "items": [{ "type": "userMessage", "id": u, "clientId": c }] }]), None)
        }
        2 => {
            let sid = rng.uuid();
            let cid = rng.uuid();
            let nid = rng.uuid();
            (
                json!([{ "items": [
                    { "type": "steeringUserMessage", "id": sid, "clientUserMessageId": cid, "serverUserMessageId": nid, "status": "accepted" },
                    { "type": "steered", "id": nid }
                ] }]),
                None,
            )
        }
        3 => {
            let sid = rng.uuid();
            let cid = rng.uuid();
            (
                json!([{ "items": [
                    { "type": "steeringUserMessage", "id": sid, "clientUserMessageId": cid, "serverUserMessageId": null, "status": "rejected" }
                ] }]),
                None,
            )
        }
        _ => (json!([]), Some(json!({ "kind": "unsupported" }))),
    };

    let turn_a = rng.uuid();
    let sub_mode = match rng.below(10) {
        0 | 1 => DesktopSubMode::Turn(turn_a),
        2 => DesktopSubMode::TurnId(turn_a),
        3 => DesktopSubMode::Refused(Some("Peer input rejected".into())),
        4 => DesktopSubMode::Refused(None),
        5 => DesktopSubMode::Malformed,
        6 => DesktopSubMode::DropAck,
        7 => DesktopSubMode::SteerEndedThenIdle(turn_a),
        8 => DesktopSubMode::SteerEndedStillActive,
        _ => {
            if rng.below(2) == 0 {
                DesktopSubMode::SteerEndedTwice
            } else {
                DesktopSubMode::BadAccepted
            }
        }
    };

    let (timeout_ms, stall_at) = if op == "cwd" && rng.below(6) == 0 {
        (Some(45), Some("thread-owner-discovery".into()))
    } else if op == "inputs" && rng.below(8) == 0 {
        (Some(45), Some("thread-stream-following-changed".into()))
    } else {
        (None, None)
    };

    let call_thread_id = if op == "deliver" && rng.below(15) == 0 { "not-a-uuid".into() } else { thread_id.clone() };
    let message_id = if op == "deliver" && rng.below(15) == 0 { "bad-msg-id".into() } else { rng.uuid() };

    let mut watch_patches = Vec::new();
    let mut watch_after_status = status_type.clone();
    let mut watch_after_flags = active_flags.clone();
    let mut watch_after_perms = permissions.clone();
    let mut watch_close_on_second_follow = false;
    if op == "watch" && matches!(bad_frame, DesktopBadFrame::None) && supports_untrusted && !owner_id.is_empty() {
        watch_after_status = (*rng.pick(&["idle", "active", "notLoaded"])).to_owned();
        watch_after_flags = if watch_after_status == "active" && rng.below(2) == 0 {
            Some(vec!["waitingOnApproval".into()])
        } else {
            Some(vec![])
        };
        watch_after_perms = random_permissions(rng);
        if rng.below(4) != 0 {
            let patch_list = match rng.below(6) {
                0 => {
                    json!([{ "path": ["threadRuntimeStatus"], "value": { "type": "active", "activeFlags": ["waitingOnApproval"] } }])
                }
                1 => json!([{ "path": ["threadRuntimeStatus", "type"], "value": "idle" }]),
                2 => {
                    json!([{ "path": ["currentPermissions"], "value": { "approvalPolicy": "never", "sandboxPolicy": { "type": "dangerFullAccess" } } }])
                }
                3 => json!([{ "path": ["currentPermissions", "approvalPolicy"], "value": "never" }]),
                4 => json!([{ "path": [] }]),
                _ => json!([
                    { "path": ["threadRuntimeStatus"], "value": "corrupt" },
                    { "path": ["currentPermissions"], "value": "corrupt" }
                ]),
            };
            watch_patches.push(json!({
                "type": "broadcast", "sourceClientId": owner_id, "method": "thread-stream-state-changed",
                "version": 11, "params": { "conversationId": thread_id, "change": { "type": "patches", "patches": patch_list } }
            }));
            watch_close_on_second_follow = true;
        }
    }

    DesktopScenario {
        op,
        thread_id,
        call_thread_id,
        message_id,
        text: format!("msg-{}", rng.next_u32()),
        timeout_ms,
        cwd: cwd.to_owned(),
        status_type,
        active_flags,
        permissions,
        supports_untrusted,
        owner_id,
        turns,
        turn_history,
        chunk_split,
        inject_discovery,
        bad_frame,
        sub_mode,
        stall_at,
        watch_patches,
        watch_after_status,
        watch_after_flags,
        watch_after_perms,
        watch_close_on_second_follow,
    }
}

async fn run_desktop_rust(path: &str, sc: &DesktopScenario) -> Value {
    let states: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    let disconnected = Rc::new(Cell::new(false));
    let res: Result<Value, DeliveryError> = match sc.op {
        "runtime" => read_desktop_runtime(path, &sc.call_thread_id).await.map(|r| norm_runtime(&r)),
        "cwd" => read_desktop_cwd(path, &sc.call_thread_id, sc.timeout_ms).await.map(Value::from),
        "inputs" => read_desktop_inputs(path, &sc.call_thread_id, sc.timeout_ms).await.map(|i| {
            let latest = match i.latest {
                LatestInput::Unknown => json!("unknown"),
                LatestInput::None => Value::Null,
                LatestInput::Input(inp) => json!({ "id": inp.id, "clientId": inp.client_id }),
            };
            let consumed: Vec<Value> =
                i.consumed.into_iter().map(|c| json!({ "id": c.id, "clientId": c.client_id })).collect();
            let lost: Vec<Value> = i.lost.into_iter().map(|l| json!({ "id": l.id, "clientId": l.client_id })).collect();
            let withdrawn: Vec<Value> = i
                .withdrawn
                .into_iter()
                .map(|w| match w.reason {
                    Some(reason) => json!({ "id": w.input.id, "clientId": w.input.client_id, "reason": reason }),
                    None => json!({ "id": w.input.id, "clientId": w.input.client_id }),
                })
                .collect();
            json!({ "latest": latest, "consumed": consumed, "lost": lost, "withdrawn": withdrawn })
        }),
        "deliver" => deliver_to_desktop(path, &sc.call_thread_id, &sc.message_id, &sc.text)
            .await
            .map(|d| json!({ "status": d.status, "turnId": d.turn_id })),
        "watch" => {
            let (done_tx, done_rx) = oneshot::channel::<()>();
            let done_tx = Rc::new(RefCell::new(Some(done_tx)));
            let st_c = Rc::clone(&states);
            let disc_c = Rc::clone(&disconnected);
            match watch_desktop(
                path,
                &sc.call_thread_id,
                Rc::new(move |rt| {
                    st_c.borrow_mut().push(norm_runtime(&rt));
                    Ok(())
                }),
                Rc::new(move || {
                    disc_c.set(true);
                    if let Some(tx) = done_tx.borrow_mut().take() {
                        let _ = tx.send(());
                    }
                }),
            )
            .await
            {
                Ok(stop) => {
                    let _ = tokio::time::timeout(Duration::from_millis(80), done_rx).await;
                    stop();
                    sleep(Duration::from_millis(10)).await;
                    Ok(Value::Null)
                }
                Err(err) => {
                    sleep(Duration::from_millis(10)).await;
                    Err(err)
                }
            }
        }
        other => panic!("unknown desktop op {other}"),
    };
    let st_val = Value::Array(states.borrow().clone());
    let disc_val = disconnected.get();
    match res {
        Ok(value) => json!({ "ok": true, "value": value, "states": st_val, "disconnected": disc_val }),
        Err(err) => {
            json!({ "ok": false, "error": delivery_err_shape(&err), "states": st_val, "disconnected": disc_val })
        }
    }
}

async fn run_desktop_oracle(seed: u32, count: usize) {
    let root = temporary(&format!("codex-desktop-oracle-{seed}-"));
    let root_str = text(root.path());
    let server = OracleDesktopServer::start(&root_str).await;
    let mut ts = TsPeer::start(&root_str).await;
    let mut rng = Rng(seed);

    for seq in 0..count {
        let sc = gen_desktop_scenario(&mut rng, &root_str);

        server.reset(&sc);
        let rust_out = run_desktop_rust(&server.path, &sc).await;
        // Let any trailing following:false frame arrive before reading frames.
        sleep(Duration::from_millis(5)).await;
        let rust_frames = server.take_frames();

        server.reset(&sc);
        let bun_out = ts
            .call(&json!({
                "cmd": "desktop",
                "op": sc.op,
                "path": server.path,
                "threadId": sc.call_thread_id,
                "timeoutMs": sc.timeout_ms,
                "messageId": sc.message_id,
                "text": sc.text,
                "waitMs": 80,
            }))
            .await;
        sleep(Duration::from_millis(5)).await;
        let bun_frames = server.take_frames();

        assert_eq!(
            rust_out, bun_out,
            "desktop oracle seed={seed} seq={seq} op={} output mismatch\nrust={rust_out}\nbun ={bun_out}",
            sc.op
        );
        assert_eq!(
            rust_frames, bun_frames,
            "desktop oracle seed={seed} seq={seq} op={} frame mismatch\nrust={rust_frames:?}\nbun ={bun_frames:?}",
            sc.op
        );
    }
    ts.quit().await;
}

// ============================================================================
// App-server 2-way seeded oracle (500 sequences x 2 seeds)
// ============================================================================

struct AsyncUnixIo {
    stream: UnixStream,
    want: Interest,
}
impl AsyncUnixIo {
    fn new(stream: UnixStream) -> Self {
        Self { stream, want: Interest::READABLE }
    }
}
impl Read for AsyncUnixIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.stream.try_read(buf) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                self.want = Interest::READABLE;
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
                self.want = Interest::WRITABLE;
                Err(e)
            }
            other => other,
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
enum AppSubmitMode {
    Ok(String),
    Refused(i64, String),
    DropAck,
    WithholdAck,
    PhoneSteerOk(String),
    PhoneSteerEndedThenIdle(String),
    PhoneSteerEndedStillActive,
    PhoneNoInProgressTurn(String),
}

#[derive(Clone)]
struct AppScenario {
    op: &'static str,
    thread_id: String,
    call_thread_id: String,
    input_id: String,
    text: String,
    phone: bool,
    timeout_ms: Option<u64>,
    cwd: String,
    status_type: String,
    active_flags: Option<Vec<String>>,
    can_accept_direct_input: Option<Value>,
    permissions: Value,
    queue_len: usize,
    loaded_ids: Vec<String>,
    loaded_cursor: Option<Value>,
    pages: Vec<(Vec<Value>, Value)>,
    awaiting: Vec<String>,
    submit_mode: AppSubmitMode,
    unknown_id_noise: bool,
    observe_events: Vec<Value>,
    observe_after_status: String,
    observe_after_flags: Option<Vec<String>>,
    observe_after_queue: usize,
    observe_close_after_refresh: bool,
    observe_disconnect_once: bool,
    question_replies: Vec<Value>,
    late_request_after_close: bool,
}

struct AppServerState {
    scenario: Option<AppScenario>,
    status_type: String,
    active_flags: Option<Vec<String>>,
    queue_len: usize,
    connections: usize,
    read_count: usize,
    steer_attempts: usize,
    client_frames: Vec<String>,
}

struct OracleAppServer {
    codex_home: String,
    path: String,
    state: Rc<RefCell<AppServerState>>,
    accept: JoinHandle<()>,
}

impl OracleAppServer {
    async fn start(root: &str) -> Self {
        let codex_home = format!("{root}/codex");
        let dir = format!("{codex_home}/app-server-control");
        make_dir(&dir);
        let path = format!("{dir}/app-server-control.sock");
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let state = Rc::new(RefCell::new(AppServerState {
            scenario: None,
            status_type: "idle".into(),
            active_flags: None,
            queue_len: 0,
            connections: 0,
            read_count: 0,
            steer_attempts: 0,
            client_frames: Vec::new(),
        }));
        let st = Rc::clone(&state);
        let accept = spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let st = Rc::clone(&st);
                spawn_local(async move {
                    serve_app_oracle_conn(stream, st).await;
                });
            }
        });
        Self { codex_home, path, state, accept }
    }

    fn reset(&self, sc: &AppScenario) {
        let mut st = self.state.borrow_mut();
        st.scenario = Some(sc.clone());
        st.status_type = sc.status_type.clone();
        st.active_flags = sc.active_flags.clone();
        st.queue_len = sc.queue_len;
        st.connections = 0;
        st.read_count = 0;
        st.steer_attempts = 0;
        st.client_frames.clear();
    }

    fn take_frames(&self) -> Vec<String> {
        let raw = std::mem::take(&mut self.state.borrow_mut().client_frames);
        raw.into_iter().map(normalize_app_frame).collect()
    }
}

impl Drop for OracleAppServer {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// Keeps question answer frames verbatim (proving JS key ordering for array indexes and `__proto__`),
/// while replacing only random UUID request IDs and the Bridge version on client JSON-RPC requests.
fn normalize_app_frame(raw: String) -> String {
    let Ok(mut val) = js::parse(&raw) else { return raw };
    if val.get("method").is_some() && val.get("id").is_some() {
        val["id"] = json!("<REQ_ID>");
        // The version of the Bridge differs from the baseline (D-105).
        if let Some(version) = val.pointer_mut("/params/clientInfo/version") {
            *version = json!("<VERSION>");
        }
        return js::stringify(&val);
    }
    raw
}

async fn serve_app_oracle_conn(stream: UnixStream, state: Rc<RefCell<AppServerState>>) {
    let cfg =
        WebSocketConfig::default().max_message_size(Some(256 * 1024 * 1024)).max_frame_size(Some(256 * 1024 * 1024));
    let Some(mut ws): Option<WebSocket<AsyncUnixIo>> = accept_ws_unix(stream, AsyncUnixIo::new, cfg).await else {
        return;
    };

    let conn_num = {
        let mut st = state.borrow_mut();
        st.connections += 1;
        st.connections
    };

    let (tx, mut rx) = mpsc::unbounded_channel::<Option<String>>();
    let mut need_flush = false;

    loop {
        tokio::select! {
            biased;
            out = rx.recv(), if !need_flush => {
                match out {
                    None | Some(None) => return,
                    Some(Some(text)) => {
                        let _ = ws.write(Message::text(text));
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
                            let raw = txt.as_str().to_owned();
                            let scenario = {
                                let mut st = state.borrow_mut();
                                st.client_frames.push(raw.clone());
                                st.scenario.clone()
                            };
                            let Some(sc) = scenario else { return };
                            let Ok(pkt) = js::parse(&raw) else { return };
                            let Some(method) = pkt["method"].as_str() else { continue };
                            let id = pkt.get("id").cloned();
                            let send = |v: Value| {
                                let _ = tx.send(Some(js::stringify(&v)));
                            };

                            if sc.unknown_id_noise && method == "initialize" {
                                send(json!({ "id": "unknown-req-id", "result": { "ignored": true } }));
                                send(json!({ "id": 9999, "result": { "ignored": true } }));
                            }

                            match method {
                                "initialize" => send(json!({ "id": id, "result": { "serverInfo": { "name": "fake" } } })),
                                "initialized" => {}
                                "thread/loaded/list" => {
                                    let mut res = json!({ "data": sc.loaded_ids });
                                    if let Some(cur) = &sc.loaded_cursor {
                                        res["nextCursor"] = cur.clone();
                                    }
                                    send(json!({ "id": id, "result": res }));
                                }
                                "thread/read" => {
                                    let reads = {
                                        let mut st = state.borrow_mut();
                                        st.read_count += 1;
                                        st.read_count
                                    };
                                    let st = state.borrow();
                                    let mut status = json!({ "type": st.status_type });
                                    if let Some(flags) = &st.active_flags {
                                        status["activeFlags"] = json!(flags);
                                    }
                                    let mut thread = json!({ "id": sc.thread_id, "cwd": sc.cwd, "status": status });
                                    if let Some(can) = &sc.can_accept_direct_input {
                                        thread["canAcceptDirectInput"] = can.clone();
                                    }
                                    drop(st);
                                    send(json!({ "id": id, "result": { "thread": thread } }));
                                    if (sc.op == "observe" || sc.op == "watch_codex") && reads >= 3 && sc.observe_close_after_refresh {
                                        let tx_c = tx.clone();
                                        spawn_local(async move {
                                            sleep(Duration::from_millis(12)).await;
                                            let _ = tx_c.send(None);
                                        });
                                    }
                                }
                                "thread/queue/list" => {
                                    let qlen = state.borrow().queue_len;
                                    let data: Vec<Value> = (0..qlen).map(|i| json!({ "id": format!("q-{i}") })).collect();
                                    send(json!({ "id": id, "result": { "data": data } }));
                                }
                                "thread/resume" => {
                                    let st = state.borrow();
                                    let mut status = json!({ "type": st.status_type });
                                    if let Some(flags) = &st.active_flags {
                                        status["activeFlags"] = json!(flags);
                                    }
                                    let mut thread = json!({ "id": sc.thread_id, "cwd": sc.cwd, "status": status });
                                    if let Some(can) = &sc.can_accept_direct_input {
                                        thread["canAcceptDirectInput"] = can.clone();
                                    }
                                    drop(st);
                                    send(json!({
                                        "id": id,
                                        "result": {
                                            "thread": thread,
                                            "approvalPolicy": sc.permissions["approvalPolicy"],
                                            "sandbox": sc.permissions["sandboxPolicy"]
                                        }
                                    }));
                                    if conn_num == 1 && (sc.op == "observe" || sc.op == "watch_codex") {
                                        if sc.observe_disconnect_once {
                                            let tx_c = tx.clone();
                                            let st_c = Rc::clone(&state);
                                            let after_st = sc.observe_after_status.clone();
                                            let after_fl = sc.observe_after_flags.clone();
                                            let after_q = sc.observe_after_queue;
                                            spawn_local(async move {
                                                sleep(Duration::from_millis(15)).await;
                                                {
                                                    let mut s = st_c.borrow_mut();
                                                    s.status_type = after_st;
                                                    s.active_flags = after_fl;
                                                    s.queue_len = after_q;
                                                }
                                                let _ = tx_c.send(None);
                                            });
                                        } else if !sc.observe_events.is_empty() {
                                            let events = sc.observe_events.clone();
                                            let tx_c = tx.clone();
                                            let st_c = Rc::clone(&state);
                                            let after_st = sc.observe_after_status.clone();
                                            let after_fl = sc.observe_after_flags.clone();
                                            let after_q = sc.observe_after_queue;
                                            spawn_local(async move {
                                                sleep(Duration::from_millis(10)).await;
                                                {
                                                    let mut s = st_c.borrow_mut();
                                                    s.status_type = after_st;
                                                    s.active_flags = after_fl;
                                                    s.queue_len = after_q;
                                                }
                                                for ev in events {
                                                    let _ = tx_c.send(Some(js::stringify(&ev)));
                                                }
                                            });
                                        }
                                    }
                                }
                                "thread/items/list" => {
                                    let cursor = pkt["params"]["cursor"].as_str();
                                    let page_idx = match cursor {
                                        None => 0,
                                        Some("p1") => 1,
                                        Some("p2") => 2,
                                        _ => sc.pages.len().saturating_sub(1),
                                    };
                                    let (items, next) = sc.pages.get(page_idx).cloned().unwrap_or((vec![], Value::Null));
                                    let data: Vec<Value> = items.into_iter().map(|item| json!({ "item": item })).collect();
                                    send(json!({ "id": id, "result": { "data": data, "nextCursor": next } }));
                                }
                                "thread/turns/list" => {
                                    let turn_data = match &sc.submit_mode {
                                        AppSubmitMode::PhoneNoInProgressTurn(_) => json!([{ "id": sc.thread_id, "status": "completed" }]),
                                        _ => json!([{ "id": sc.thread_id, "status": "inProgress" }]),
                                    };
                                    send(json!({ "id": id, "result": { "data": turn_data } }));
                                }
                                "turn/steer" => {
                                    let attempt = {
                                        let mut st = state.borrow_mut();
                                        st.steer_attempts += 1;
                                        st.steer_attempts
                                    };
                                    match &sc.submit_mode {
                                        AppSubmitMode::PhoneSteerOk(tid) => send(json!({ "id": id, "result": { "turnId": tid } })),
                                        AppSubmitMode::PhoneSteerEndedThenIdle(_) if attempt == 1 => {
                                            state.borrow_mut().status_type = "idle".into();
                                            send(json!({ "id": id, "error": { "code": -32600, "message": "no active turn to steer" } }));
                                        }
                                        AppSubmitMode::PhoneSteerEndedStillActive => {
                                            send(json!({ "id": id, "error": { "code": -32600, "message": "no active turn to steer" } }));
                                        }
                                        AppSubmitMode::Refused(code, msg) => {
                                            send(json!({ "id": id, "error": { "code": code, "message": msg } }));
                                        }
                                        AppSubmitMode::DropAck => return,
                                        AppSubmitMode::WithholdAck => {}
                                        _ => send(json!({ "id": id, "result": { "turnId": sc.thread_id } })),
                                    }
                                }
                                "turn/start" => match &sc.submit_mode {
                                    AppSubmitMode::Ok(tid)
                                    | AppSubmitMode::PhoneSteerOk(tid)
                                    | AppSubmitMode::PhoneSteerEndedThenIdle(tid)
                                    | AppSubmitMode::PhoneNoInProgressTurn(tid) => {
                                        send(json!({ "id": id, "result": { "turn": { "id": tid } } }));
                                    }
                                    AppSubmitMode::Refused(code, msg) => {
                                        send(json!({ "id": id, "error": { "code": code, "message": msg } }));
                                    }
                                    AppSubmitMode::DropAck => return,
                                    AppSubmitMode::WithholdAck => {}
                                    AppSubmitMode::PhoneSteerEndedStillActive => {
                                        send(json!({ "id": id, "error": { "code": -32000, "message": "still active" } }));
                                    }
                                },
                                _ => send(json!({ "id": id, "error": { "code": -32601, "message": "unknown method" } })),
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

fn gen_app_scenario(rng: &mut Rng, cwd: &str) -> AppScenario {
    let thread_id = rng.uuid();
    let op = *rng.pick(&["loaded", "discover", "runtime", "cwd", "inputs", "submit", "observe", "watch_codex"]);
    let status_type = (*rng.pick(&["idle", "active", "notLoaded", "other"])).to_owned();
    let active_flags = match rng.below(4) {
        0 => None,
        1 => Some(vec![]),
        2 => Some(vec!["waitingOnApproval".into()]),
        _ => Some(vec!["waitingOnUserInput".into()]),
    };
    let can_accept_direct_input = match rng.below(5) {
        0 => Some(json!(false)),
        1 => Some(Value::Null),
        2 => None,
        _ => Some(json!(true)),
    };
    let permissions = match rng.below(6) {
        0 => json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "dangerFullAccess" } }),
        1 => json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "workspaceWrite" } }),
        2 => json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "readOnly" } }),
        3 => json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "externalSandbox" } }),
        4 => json!({ "approvalPolicy": "never", "sandboxPolicy": { "type": "other" } }),
        _ => {
            json!({ "approvalPolicy": { "reject": { "sandbox_approval": true } }, "sandboxPolicy": { "type": "dangerFullAccess" } })
        }
    };
    let queue_len = usize::from(rng.below(3) == 0);
    let loaded_ids = if rng.below(3) == 0 { vec![] } else { vec![thread_id.clone(), rng.uuid()] };
    let loaded_cursor = match rng.below(4) {
        0 => None,
        1 => Some(Value::Null),
        2 => Some(json!("")),
        _ => Some(json!("more-threads")),
    };

    let id1 = rng.uuid();
    let cid1 = rng.uuid();
    let id2 = rng.uuid();
    let cid2 = rng.uuid();
    let id3 = rng.uuid();
    let hdr =
        format!("{}\nhello", peer_header(&rng.uuid(), Some(&asb_core::js::Units::from("asb-support")), Some(&cid1)));
    let marker = js::stringify(&json!({ "inputId": cid2, "content": "old 0.6.0" }));
    let (pages, awaiting) = match rng.below(6) {
        0 => (vec![(vec![], Value::Null)], vec![]),
        1 => (
            vec![
                (vec![json!({ "type": "userMessage", "id": id1, "clientId": cid1 })], json!("p1")),
                (
                    vec![
                        json!({ "type": "functionCallOutput", "id": id2, "name": "peer_message", "namespace": "asb_bridge", "output": marker }),
                    ],
                    Value::Null,
                ),
            ],
            vec![cid2.clone()],
        ),
        2 => (
            vec![
                (
                    vec![
                        json!({ "type": "functionCallOutput", "id": id1, "name": "peer_message", "namespace": "asb_bridge", "output": hdr }),
                    ],
                    json!(""),
                ),
                (vec![json!({ "type": "userMessage", "id": id3 })], Value::Null),
            ],
            vec![rng.uuid()],
        ),
        3 => (
            vec![
                (vec![json!({ "type": "agentMessage", "id": id1 })], json!("p1")),
                (
                    vec![json!({ "type": "functionCallOutput", "id": id2, "name": "other", "namespace": null })],
                    json!("p1"),
                ),
            ],
            vec![rng.uuid()],
        ),
        4 => (
            vec![(
                vec![
                    json!({ "type": "functionCallOutput", "id": id1, "name": "peer_message", "namespace": "asb_bridge", "output": "invalid output" }),
                ],
                Value::Null,
            )],
            vec![],
        ),
        _ => (
            vec![
                (vec![json!({ "type": "agentMessage", "id": id1 })], json!("p1")),
                (vec![json!({ "type": "userMessage", "id": id2, "clientId": null })], Value::Null),
            ],
            vec![],
        ),
    };

    let phone = op == "submit" && rng.below(2) == 0;
    let turn_id = rng.uuid();
    let submit_mode = match rng.below(8) {
        0 => AppSubmitMode::Ok(turn_id),
        1 => AppSubmitMode::Refused(-32000, "Refused by server".into()),
        2 => AppSubmitMode::DropAck,
        3 => AppSubmitMode::WithholdAck,
        4 => AppSubmitMode::PhoneSteerOk(turn_id),
        5 => AppSubmitMode::PhoneSteerEndedThenIdle(turn_id),
        6 => AppSubmitMode::PhoneSteerEndedStillActive,
        _ => AppSubmitMode::PhoneNoInProgressTurn(turn_id),
    };
    let timeout_ms = if matches!(submit_mode, AppSubmitMode::WithholdAck) {
        Some(45)
    } else if op == "observe" {
        Some(60)
    } else {
        None
    };

    let call_thread_id = if op == "runtime" && rng.below(15) == 0 { "not-a-uuid".into() } else { thread_id.clone() };
    let input_id = if op == "submit" && rng.below(15) == 0 { "bad-input-id".into() } else { rng.uuid() };

    let mut observe_events = Vec::new();
    let mut question_replies = Vec::new();
    let mut observe_close_after_refresh = false;
    let mut observe_disconnect_once = false;
    let mut late_request_after_close = false;
    let observe_after_status = (*rng.pick(&["idle", "active"])).to_owned();
    let observe_after_flags = if observe_after_status == "active" && rng.below(2) == 0 {
        Some(vec!["waitingOnApproval".into()])
    } else {
        Some(vec![])
    };
    let observe_after_queue = usize::from(rng.below(3) == 0);

    if op == "observe" {
        late_request_after_close = rng.below(6) == 0;
        // Foreign thread events with id and thread/closed must always be ignored!
        observe_events.push(json!({
            "id": 77, "method": "item/tool/requestUserInput",
            "params": { "threadId": "foreign-thread", "questions": [] }
        }));
        observe_events.push(json!({
            "method": "thread/closed",
            "params": { "threadId": "foreign-thread" }
        }));

        match rng.below(6) {
            0 => {
                // Question with array-index "0", "option", and "__proto__" keys + numeric id 1 vs string id "1"!
                let opts = json!([{ "label": "A", "description": "d1" }, { "label": "B", "description": "d2" }]);
                let q_set = json!([
                    { "id": "option", "header": "H1", "question": "Pick", "isOther": false, "isSecret": false, "options": opts },
                    { "id": "__proto__", "header": "H2", "question": "Free", "isOther": true, "isSecret": false, "options": [{ "label": "X", "description": "" }] },
                    { "id": "0", "header": "H3", "question": "Zero", "isOther": false, "isSecret": false, "options": [{ "label": "Z", "description": "" }] }
                ]);
                // Pre-resolved requestId 5 must never be shown!
                observe_events.push(
                    json!({ "method": "serverRequest/resolved", "params": { "threadId": thread_id, "requestId": 5 } }),
                );
                observe_events.push(json!({ "id": 5, "method": "item/tool/requestUserInput", "params": { "threadId": thread_id, "questions": q_set } }));
                // Numeric 1 and string "1" are distinct questions!
                observe_events.push(json!({ "id": 1, "method": "item/tool/requestUserInput", "params": { "threadId": thread_id, "questions": q_set } }));
                observe_events.push(json!({ "id": "1", "method": "item/tool/requestUserInput", "params": { "threadId": thread_id, "questions": [{ "id": "q1", "header": "H", "question": "Q", "isOther": false, "isSecret": false, "options": opts }] } }));
                // Duplicate question id and secret question must be ignored.
                observe_events.push(json!({ "id": 9, "method": "item/tool/requestUserInput", "params": { "threadId": thread_id, "questions": [
                    { "id": "dup", "header": "H", "question": "Q", "isOther": false, "isSecret": false, "options": opts },
                    { "id": "dup", "header": "H", "question": "Q", "isOther": false, "isSecret": false, "options": opts }
                ] } }));
                observe_events.push(json!({ "id": 10, "method": "item/tool/requestUserInput", "params": { "threadId": thread_id, "questions": [
                    { "id": "sec", "header": "H", "question": "Q", "isOther": false, "isSecret": true, "options": opts }
                ] } }));
                question_replies.push(json!({ "kind": "answers", "delayMs": 0, "answers": [
                    { "selected": ["A"] }, { "selected": [], "other": "custom" }, { "selected": ["Z"] }
                ] }));
                question_replies.push(json!({ "kind": "answers", "delayMs": 0, "answers": [
                    { "selected": ["B"] }
                ] }));
            }
            1 => {
                // Invalid answer validation (disallowed other / unknown option) -> no response sent!
                let opts = json!([{ "label": "A", "description": "d" }]);
                observe_events.push(json!({ "id": "bad-ans", "method": "item/tool/requestUserInput", "params": { "threadId": thread_id, "questions": [
                    { "id": "q1", "header": "H", "question": "Q", "isOther": false, "isSecret": false, "options": opts }
                ] } }));
                question_replies
                    .push(json!({ "kind": "answers", "delayMs": 0, "answers": [{ "selected": [], "other": "nope" }] }));
            }
            2 => {
                // Settings update + status change + refresh + close!
                observe_events.push(json!({
                    "method": "thread/settings/updated",
                    "params": { "threadId": thread_id, "threadSettings": { "approvalPolicy": "never", "sandboxPolicy": { "type": "dangerFullAccess" } } }
                }));
                observe_close_after_refresh = true;
            }
            3 => {
                // Thread closed -> ThreadUnavailable disconnect!
                observe_events.push(json!({ "method": "thread/closed", "params": { "threadId": thread_id } }));
            }
            4 => {
                // Malformed thread/settings/updated -> disconnect with zod error!
                observe_events.push(json!({ "method": "thread/settings/updated", "params": { "threadId": thread_id, "threadSettings": {} } }));
            }
            _ => {
                // Queue change triggers refresh!
                observe_events.push(json!({ "method": "thread/queue/changed", "params": { "threadId": thread_id } }));
                observe_close_after_refresh = true;
            }
        }
    } else if op == "watch_codex" {
        if rng.below(2) == 0 {
            observe_events.push(json!({ "method": "thread/closed", "params": { "threadId": thread_id } }));
        } else {
            observe_disconnect_once = true;
        }
    }

    AppScenario {
        op,
        thread_id,
        call_thread_id,
        input_id,
        text: format!("app-msg-{}", rng.next_u32()),
        phone,
        timeout_ms,
        cwd: cwd.to_owned(),
        status_type,
        active_flags,
        can_accept_direct_input,
        permissions,
        queue_len,
        loaded_ids,
        loaded_cursor,
        pages,
        awaiting,
        submit_mode,
        unknown_id_noise: rng.below(3) == 0,
        observe_events,
        observe_after_status,
        observe_after_flags,
        observe_after_queue,
        observe_close_after_refresh,
        observe_disconnect_once,
        question_replies,
        late_request_after_close,
    }
}

async fn run_app_rust(server: &OracleAppServer, ipc_path: &str, sc: &AppScenario) -> Value {
    let states: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    let question_cards: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    let disconnected = Rc::new(Cell::new(false));
    let disconnect_error: Rc<RefCell<Value>> = Rc::new(RefCell::new(Value::Null));

    let res: Result<Value, Value> = match sc.op {
        "loaded" => loaded_app_server_threads(&server.path, Platform::CURRENT)
            .await
            .map(|set| {
                let mut list: Vec<String> = set.into_iter().collect();
                list.sort();
                json!(list)
            })
            .map_err(|e| app_err_shape(&e)),
        "discover" => discover_target(&server.codex_home, ipc_path, &sc.call_thread_id, Platform::CURRENT)
            .await
            .map(|t| json!({ "kind": t.kind, "path": t.path }))
            .map_err(|e| io_err_shape(&e)),
        "runtime" => with_app_server(
            &server.path,
            &sc.call_thread_id,
            |s| async move { s.runtime().await },
            sc.timeout_ms,
            Platform::CURRENT,
        )
        .await
        .map(|r| norm_runtime(&r))
        .map_err(|e| app_err_shape(&e)),
        "cwd" => with_app_server(
            &server.path,
            &sc.call_thread_id,
            |s| async move { s.cwd().await },
            sc.timeout_ms,
            Platform::CURRENT,
        )
        .await
        .map(Value::from)
        .map_err(|e| app_err_shape(&e)),
        "inputs" => {
            let awaiting = sc.awaiting.clone();
            with_app_server(
                &server.path,
                &sc.call_thread_id,
                move |s| async move { s.inputs(&awaiting).await },
                sc.timeout_ms,
                Platform::CURRENT,
            )
            .await
            .map(|i| {
                let latest = match i.latest {
                    LatestInput::Unknown => json!("unknown"),
                    LatestInput::None => Value::Null,
                    LatestInput::Input(inp) => json!({ "id": inp.id, "clientId": inp.client_id }),
                };
                let consumed: Vec<Value> =
                    i.consumed.into_iter().map(|c| json!({ "id": c.id, "clientId": c.client_id })).collect();
                json!({ "latest": latest, "consumed": consumed, "lost": [], "withdrawn": [] })
            })
            .map_err(|e| app_err_shape(&e))
        }
        "submit" => {
            let iid = sc.input_id.clone();
            let txt = sc.text.clone();
            let phone = sc.phone;
            with_app_server(
                &server.path,
                &sc.call_thread_id,
                move |s| async move { s.submit(&iid, &txt, phone).await },
                sc.timeout_ms,
                Platform::CURRENT,
            )
            .await
            .map(|d| json!({ "status": d.status, "turnId": d.turn_id }))
            .map_err(|e| app_err_shape(&e))
        }
        "observe" => {
            let (done_tx, done_rx) = oneshot::channel::<()>();
            let done_tx = Rc::new(RefCell::new(Some(done_tx)));
            let disc_c = Rc::clone(&disconnected);
            let derr_c = Rc::clone(&disconnect_error);
            match AppServer::new(
                &server.path,
                Some(&sc.call_thread_id),
                Some(Rc::new(move |err| {
                    disc_c.set(true);
                    derr_c.replace(app_err_shape(&err));
                    if let Some(tx) = done_tx.borrow_mut().take() {
                        let _ = tx.send(());
                    }
                })),
                sc.timeout_ms,
                Platform::CURRENT,
            ) {
                Err(err) => Err(app_err_shape(&err)),
                Ok(client) => {
                    let reply_idx = Rc::new(Cell::new(0usize));
                    let replies = sc.question_replies.clone();
                    let cards_c = Rc::clone(&question_cards);
                    let wait_q: WaitForQuestion = Rc::new(move |questions, signal| {
                        let idx = reply_idx.get();
                        reply_idx.set(idx + 1);
                        let spec = replies.get(idx).cloned().unwrap_or_else(|| json!({ "kind": "null", "delayMs": 0 }));
                        cards_c.borrow_mut().push(questions.to_value());
                        Box::pin(async move {
                            let delay = spec["delayMs"].as_u64().unwrap_or(0);
                            if delay > 0 {
                                tokio::select! {
                                    _ = sleep(Duration::from_millis(delay)) => {}
                                    _ = signal.aborted() => {}
                                }
                            }
                            if signal.is_aborted() {
                                return None;
                            }
                            if spec["kind"] == "answers" {
                                return Some(Lossless::from(spec["answers"].clone()));
                            }
                            None
                        })
                    });
                    let st_c = Rc::clone(&states);
                    let run_res = async {
                        client.connect().await?;
                        client
                            .observe(
                                Rc::new(move |rt| {
                                    st_c.borrow_mut().push(norm_runtime(&rt));
                                    Ok(())
                                }),
                                Some(wait_q),
                            )
                            .await?;
                        Ok::<(), AppServerError>(())
                    }
                    .await;
                    match run_res {
                        Ok(()) => {
                            let _ = tokio::time::timeout(Duration::from_millis(60), done_rx).await;
                            client.close();
                            let mut late_error = Value::Null;
                            if sc.late_request_after_close {
                                sleep(Duration::from_millis(20)).await;
                                if let Err(e) = client
                                    .request("thread/read", Lossless::from(json!({ "threadId": sc.call_thread_id })))
                                    .await
                                {
                                    late_error = app_err_shape(&e);
                                }
                            }
                            Ok(json!({ "lateError": late_error }))
                        }
                        Err(err) => {
                            client.close();
                            Err(app_err_shape(&err))
                        }
                    }
                }
            }
        }
        "watch_codex" => {
            let (done_tx, done_rx) = oneshot::channel::<()>();
            let done_tx = Rc::new(RefCell::new(Some(done_tx)));
            let st_c = Rc::clone(&states);
            let disc_c = Rc::clone(&disconnected);
            match watch_codex(
                &Target::app_server(&server.path),
                &sc.call_thread_id,
                Rc::new(move |rt| {
                    st_c.borrow_mut().push(norm_runtime(&rt));
                    Ok(())
                }),
                Rc::new(move || {
                    disc_c.set(true);
                    if let Some(tx) = done_tx.borrow_mut().take() {
                        let _ = tx.send(());
                    }
                }),
                None,
            )
            .await
            {
                Ok(stop) => {
                    let wait_ms = if sc.observe_disconnect_once { 380 } else { 80 };
                    let _ = tokio::time::timeout(Duration::from_millis(wait_ms), done_rx).await;
                    stop();
                    sleep(Duration::from_millis(10)).await;
                    Ok(Value::Null)
                }
                Err(err) => Err(app_err_shape(&err)),
            }
        }
        other => panic!("unknown app-server op {other}"),
    };

    let st_val = Value::Array(states.borrow().clone());
    let disc_val = disconnected.get();
    let derr_val = disconnect_error.borrow().clone();
    let cards_val = Value::Array(question_cards.borrow().clone());
    match res {
        Ok(value) => json!({
            "ok": true, "value": value, "states": st_val, "disconnected": disc_val,
            "disconnectError": derr_val, "questionCards": cards_val
        }),
        Err(error) => json!({
            "ok": false, "error": error, "states": st_val, "disconnected": disc_val,
            "disconnectError": derr_val, "questionCards": cards_val
        }),
    }
}

async fn run_app_server_oracle(seed: u32, count: usize) {
    let root = temporary(&format!("codex-app-oracle-{seed}-"));
    let root_str = text(root.path());
    let ipc_path = format!("{root_str}/ipc/ipc.sock");
    let server = OracleAppServer::start(&root_str).await;
    let mut ts = TsPeer::start(&root_str).await;
    let mut rng = Rng(seed);

    for seq in 0..count {
        let sc = gen_app_scenario(&mut rng, &root_str);

        server.reset(&sc);
        let rust_out = run_app_rust(&server, &ipc_path, &sc).await;
        sleep(Duration::from_millis(5)).await;
        let rust_frames = server.take_frames();

        server.reset(&sc);
        let wait_ms = if sc.op == "watch_codex" && sc.observe_disconnect_once { 380 } else { 60 };
        let bun_out = ts
            .call(&json!({
                "cmd": "app_server",
                "op": sc.op,
                "path": server.path,
                "codexHome": server.codex_home,
                "ipcPath": ipc_path,
                "threadId": sc.call_thread_id,
                "timeoutMs": sc.timeout_ms,
                "awaiting": sc.awaiting,
                "inputId": sc.input_id,
                "text": sc.text,
                "phone": sc.phone,
                "waitMs": wait_ms,
                "questionReplies": sc.question_replies,
                "lateRequestAfterClose": sc.late_request_after_close,
            }))
            .await;
        sleep(Duration::from_millis(5)).await;
        let bun_frames = server.take_frames();

        assert_eq!(
            rust_out, bun_out,
            "app-server oracle seed={seed} seq={seq} op={} output mismatch\nrust={rust_out}\nbun ={bun_out}",
            sc.op
        );
        assert_eq!(
            rust_frames, bun_frames,
            "app-server oracle seed={seed} seq={seq} op={} frame mismatch\nrust={rust_frames:?}\nbun ={bun_frames:?}",
            sc.op
        );
    }
    ts.quit().await;
}

#[test]
#[ignore = "live Bun comparison; run with ASB_BASELINE=... -- --ignored"]
fn two_way_oracle_desktop_seed_1337() {
    run(run_desktop_oracle(1337, 500));
}

#[test]
#[ignore = "live Bun comparison; run with ASB_BASELINE=... -- --ignored"]
fn two_way_oracle_desktop_seed_202604() {
    run(run_desktop_oracle(202_604, 500));
}

#[test]
#[ignore = "live Bun comparison; run with ASB_BASELINE=... -- --ignored"]
fn two_way_oracle_app_server_seed_1337() {
    run(run_app_server_oracle(1337, 500));
}

#[test]
#[ignore = "live Bun comparison; run with ASB_BASELINE=... -- --ignored"]
fn two_way_oracle_app_server_seed_202604() {
    run(run_app_server_oracle(202_604, 500));
}
