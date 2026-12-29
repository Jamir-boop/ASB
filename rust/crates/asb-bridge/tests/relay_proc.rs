//! Real-process integration tests for the ASB message relay (`bridge/test/relay.test.ts` + BRR-095..228, 361..368).
//! Self-dispatches `--run-relay [--refresh-ms N] [--platform linux|win32]` through `own_program()`.

#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{self, BufRead as _, Read as _};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asb_bridge::claude_input::{
    ClaudeInputDeps, ClaudeNativeOutcome, claude_input_line, deliver_claude_native, deliver_claude_native_with_deps,
};
use asb_bridge::outbound::{ExactReceipt, OutboundHandlers, outbound_server};
use asb_bridge::peer::{
    Frame, FrameKind, Inbox, SendOptions, Sender, hop_chain, inbox, peers, send_frames, socket_path, user_frame,
    write_peer_key,
};
use asb_bridge::platform::{key_name, pid_domain, process_start};
use asb_bridge::relay::plan::{RemoteAgent, RemotePeer};
use asb_bridge::relay::receipts::{ForwardOutcome, forward_outcome};
use asb_bridge::relay::rows::{DeliverSender, FrameHandler, RowStore, live_peers, remove_stale_rows};
use asb_bridge::relay::server::{RelayConfig, engine_call, run_relay};
use asb_core::folder::read_dir_sorted;
use asb_core::js::{self, Lossless, Units};
use asb_core::path::join;
use asb_core::platform::{Env, Platform, Runtime, current_env};
use asb_core::platform_paths::strip_windows_verbatim_path;
use asb_core::process::{random_hex, random_uuid};
use asb_core::program::{exit, own_program, start};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{LocalSet, spawn_local};

const SOURCE_TOKEN: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const MACHINE_A: &str = "aaaaaaaaaaaaaaaa";
const MACHINE_B: &str = "bbbbbbbbbbbbbbbb";
const MACHINE_C: &str = "dddddddddddddddd";

fn run_local_with<T>(secs: u64, work: impl std::future::Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let limit = Duration::from_secs(secs);
    LocalSet::new().block_on(&runtime, async { tokio::time::timeout(limit, work).await.expect("test timed out") })
}

fn run_local<T>(work: impl std::future::Future<Output = T>) -> T {
    run_local_with(90, work)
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

fn make_dir(path: &str) {
    fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn path_str(p: &Path) -> String {
    p.to_str().unwrap().to_owned()
}

#[cfg(unix)]
fn pid_gone(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) else {
        return true;
    };
    matches!(rustix::process::test_kill_process(pid), Err(rustix::io::Errno::SRCH))
}

#[cfg(unix)]
fn send_sig(pid: u32, sig: rustix::process::Signal) {
    if let Some(pid) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) {
        let _ = rustix::process::kill_process(pid, sig);
    }
}

async fn wait_until<T>(timeout_ms: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if let Some(v) = f() {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("condition timed out after {timeout_ms} ms");
}

async fn wait_child_exit(child: &mut Child, timeout_ms: u64) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            return st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not exit within {timeout_ms} ms");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

/// Minimal async HTTP/1.1 request helper returning `(status_line, raw_headers, body)`.
async fn raw_http(port: u16, raw_request: &[u8]) -> (String, String, Vec<u8>) {
    let mut stream = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await.unwrap();
    // Ignore write error when the server rejects early (e.g. 413) and closes the connection.
    let _ = stream.write_all(raw_request).await;
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let mut tmp = [0u8; 4096];
        let n = stream.read(&mut tmp).await.unwrap();
        assert!(n > 0, "EOF before response headers");
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("").to_owned();
    let mut content_len: Option<usize> = None;
    for l in lines {
        if let Some((k, v)) = l.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse::<usize>().ok();
        }
    }
    let mut body = buf[head_end..].to_vec();
    if let Some(len) = content_len {
        while body.len() < len {
            let mut tmp = [0u8; 4096];
            let n = stream.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(len);
    } else {
        let mut rest = Vec::new();
        let _ = stream.read_to_end(&mut rest).await;
        body.extend_from_slice(&rest);
    }
    (status_line, head, body)
}

async fn http_json(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    host: Option<&str>,
    body: Option<&str>,
) -> (u16, Value) {
    let host_val = host.map(str::to_owned).unwrap_or_else(|| format!("127.0.0.1:{port}"));
    let auth_hdr = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let body_bytes = body.unwrap_or("");
    let cl_hdr = if body.is_some() { format!("Content-Length: {}\r\n", body_bytes.len()) } else { String::new() };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_val}\r\n{auth_hdr}{cl_hdr}Connection: close\r\n\r\n{body_bytes}"
    );
    let (status_line, _, raw_body) = raw_http(port, req.as_bytes()).await;
    let code: u16 = status_line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let val = serde_json::from_slice(&raw_body).unwrap_or(Value::Null);
    (code, val)
}

struct RelayProc {
    port: u16,
    token: String,
    child: Child,
    stdin: Option<std::process::ChildStdin>,
}

impl RelayProc {
    #[cfg(windows)]
    fn close_stdin(&mut self) {
        self.stdin.take();
    }

    fn kill_and_wait(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start_rust_relay(
    engine_port: u16,
    relay_dir: &str,
    refresh_ms: Option<u64>,
    platform: Option<&str>,
    extra_env: &[(&str, &str)],
) -> RelayProc {
    let exe = path_str(own_program().expect("own_program"));
    let mut args = vec!["--run-relay".to_owned()];
    if let Some(ms) = refresh_ms {
        args.push("--refresh-ms".into());
        args.push(ms.to_string());
    }
    if let Some(p) = platform {
        args.push("--platform".into());
        args.push(p.to_owned());
    }
    let mut cmd = Command::new(&exe);
    cmd.args(&args)
        .env("ASB_ENGINE_URL", format!("http://127.0.0.1:{engine_port}"))
        .env("ASB_SOURCE_TOKEN", SOURCE_TOKEN)
        .env("ASB_RELAY_DIR", relay_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn rust relay");
    let stdin = child.stdin.take().unwrap();
    let mut out = io::BufReader::new(child.stdout.take().unwrap());
    let (n, line, mut out) = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        let n = out.read_line(&mut line).unwrap();
        (n, line, out)
    })
    .await
    .unwrap();
    assert!(n > 0, "relay ended before first stdout line");
    let parsed: Value = serde_json::from_str(line.trim()).expect("valid first line json");
    let port = parsed["port"].as_u64().unwrap() as u16;
    let token = parsed["token"].as_str().unwrap().to_owned();
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    // Drain remaining stdout in background so nothing blocks.
    std::thread::spawn(move || {
        let mut sink = [0u8; 256];
        while matches!(out.read(&mut sink), Ok(k) if k > 0) {}
    });
    RelayProc { port, token, child, stdin: Some(stdin) }
}

/// Simple programmable fake HTTP engine running on a LocalSet.
type EngineHandler = Rc<dyn Fn(&str, &str, &str, Vec<u8>) -> asb_bridge::host::LocalFuture<'static, (u16, String)>>;

struct FakeHttpServer {
    port: u16,
    accept_handle: tokio::task::AbortHandle,
}

impl FakeHttpServer {
    async fn start(handler: EngineHandler) -> Self {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_handle = spawn_local(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let h = Rc::clone(&handler);
                spawn_local(async move {
                    let mut buf = Vec::new();
                    let head_end = loop {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                        let mut tmp = [0u8; 4096];
                        match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    };
                    let head_str = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                    let first = head_str.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("").to_owned();
                    let target = parts.next().unwrap_or("/").to_owned();
                    let mut content_len = 0usize;
                    let mut token_hdr = String::new();
                    for l in head_str.lines().skip(1) {
                        if let Some((k, v)) = l.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            } else if k.eq_ignore_ascii_case("x-asb-source-token") {
                                token_hdr = v.trim().to_owned();
                            }
                        }
                    }
                    let mut body = buf[head_end..].to_vec();
                    while body.len() < content_len {
                        let mut tmp = [0u8; 4096];
                        match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => body.extend_from_slice(&tmp[..n]),
                        }
                    }
                    body.truncate(content_len);
                    let (status, resp_body) = h(&method, &target, &token_hdr, body).await;
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        })
        .abort_handle();
        Self { port, accept_handle }
    }

    fn stop(self) {
        self.accept_handle.abort();
    }
}

struct FakeAgent {
    session_id: String,
    pid: u32,
    proc_start: String,
    address: String,
    socket_path: String,
    frames: Rc<RefCell<Vec<Frame>>>,
    inbox: Inbox,
    child: Option<Child>,
}

impl FakeAgent {
    async fn spawn(
        config_dir: &str,
        socket_dir: &str,
        name: &str,
        entrypoint: Option<&str>,
        peer_features: &[&str],
    ) -> Self {
        // On Windows, the relay proves that the registered process owns the pipe, so the agent is this process.
        let child = cfg!(unix).then(|| {
            Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
        });
        Self::spawn_with_child(config_dir, socket_dir, name, entrypoint, peer_features, child).await
    }

    async fn spawn_with_child(
        config_dir: &str,
        socket_dir: &str,
        name: &str,
        entrypoint: Option<&str>,
        peer_features: &[&str],
        child: Option<Child>,
    ) -> Self {
        let pid = child.as_ref().map_or_else(std::process::id, Child::id);
        let frames = Rc::new(RefCell::new(Vec::new()));
        let f_cb = Rc::clone(&frames);
        let token = Platform::CURRENT.is_windows().then(|| random_hex(16));
        let box_ = inbox(
            socket_dir,
            move |frame| {
                f_cb.borrow_mut().push(frame);
                Ok(())
            },
            Some(&format!("{pid}.sock")),
            token.as_deref(),
        )
        .unwrap();
        let addr = box_.address.clone();
        let sp = socket_path(&addr).unwrap();
        let session_id = random_uuid();
        let ps = process_start(pid).await.unwrap();
        let sessions_dir = join(&[config_dir, "sessions"]);
        let real_sessions = strip_windows_verbatim_path(&fs::canonicalize(&sessions_dir).unwrap().to_string_lossy());
        if let Some(ref tok) = token {
            write_peer_key(&real_sessions, pid, &sp, tok, &ps).unwrap();
        }
        let mut row = json!({
            "pid": pid,
            "sessionId": session_id,
            "messagingSocketPath": sp,
            "cwd": "/tmp",
            "name": name,
            "peerProtocol": 1,
            "peerFeatures": peer_features,
            "procStart": ps,
            "status": "idle",
        });
        if let Some(domain) = pid_domain(Platform::CURRENT) {
            row["pidDomain"] = json!(domain);
        }
        if let Some(ep) = entrypoint {
            row["entrypoint"] = json!(ep);
        }
        let file = join(&[&sessions_dir, &format!("{pid}.json")]);
        fs::write(&file, row.to_string()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        Self { session_id, pid, proc_start: ps, address: addr, socket_path: sp, frames, inbox: box_, child }
    }

    async fn close(mut self) {
        let _ = self.inbox.close().await;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn proxy_rows(config_dir: &str) -> Vec<asb_bridge::peer::Peer> {
    peers(config_dir).unwrap_or_default().into_iter().filter(|p| p.is_relay()).collect()
}

// --- Test 1: invalid environment (relay.test.ts:152) ---

#[cfg(unix)]
fn test_the_relay_refuses_an_invalid_environment() {
    let exe = path_str(own_program().expect("own_program"));
    for (url, tok, dir) in [
        ("http://localhost:1", SOURCE_TOKEN, "/tmp"),
        ("http://127.0.0.1:70000", SOURCE_TOKEN, "/tmp"),
        ("http://127.0.0.1:1234", "not-hex", "/tmp"),
        ("http://127.0.0.1:1234", SOURCE_TOKEN, "relative/dir"),
    ] {
        let out = Command::new(&exe)
            .arg("--run-relay")
            .env("ASB_ENGINE_URL", url)
            .env("ASB_SOURCE_TOKEN", tok)
            .env("ASB_RELAY_DIR", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "url={url} tok={tok} dir={dir}");
        assert_eq!(out.stdout, b"");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).trim(),
            "ASB relay: ASB_ENGINE_URL, ASB_SOURCE_TOKEN, and ASB_RELAY_DIR are not valid."
        );
    }
}

// --- Test 2: engine_call + forward_outcome with real loopback HTTP server (relay.test.ts:81) ---

#[cfg(unix)]
fn test_a_forwarded_message_gets_a_refused_receipt_only_when_it_was_not_sent() {
    run_local(async {
        let mode: Rc<RefCell<&'static str>> = Rc::new(RefCell::new("unknown"));
        let mode_h = Rc::clone(&mode);
        let engine = FakeHttpServer::start(Rc::new(move |_m, _t, _tok, _b| {
            let cur = *mode_h.borrow();
            Box::pin(async move {
                match cur {
                    "unknown" => (200, r#"{"ok":false,"reason":"unknown"}"#.into()),
                    "slow" => {
                        tokio::time::sleep(Duration::from_millis(800)).await;
                        (200, r#"{"ok":true,"outcome":"socket-written"}"#.into())
                    }
                    "500" => (500, "{}".into()),
                    "403" => (403, "{}".into()),
                    _ => (200, r#"{"ok":true,"outcome":"socket-written"}"#.into()),
                }
            })
        }))
        .await;
        let body = Lossless::from(json!({}));

        let r =
            engine_call(engine.port, SOURCE_TOKEN, "/api/relay/send", Some(&body), Duration::from_millis(200)).await;
        assert_eq!(forward_outcome(r.as_ref().map_err(|&e| e)), ForwardOutcome::Unknown);

        *mode.borrow_mut() = "slow";
        let r =
            engine_call(engine.port, SOURCE_TOKEN, "/api/relay/send", Some(&body), Duration::from_millis(150)).await;
        assert_eq!(forward_outcome(r.as_ref().map_err(|&e| e)), ForwardOutcome::Unknown);

        *mode.borrow_mut() = "500";
        let r =
            engine_call(engine.port, SOURCE_TOKEN, "/api/relay/send", Some(&body), Duration::from_millis(200)).await;
        assert_eq!(forward_outcome(r.as_ref().map_err(|&e| e)), ForwardOutcome::Unknown);

        *mode.borrow_mut() = "403";
        let r =
            engine_call(engine.port, SOURCE_TOKEN, "/api/relay/send", Some(&body), Duration::from_millis(200)).await;
        assert_eq!(forward_outcome(r.as_ref().map_err(|&e| e)), ForwardOutcome::MachineOffline);

        let closed = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
        let offline_port = closed.local_addr().unwrap().port();
        drop(closed);
        let r = engine_call(offline_port, SOURCE_TOKEN, "/api/relay/send", Some(&body), Duration::from_secs(2)).await;
        assert_eq!(forward_outcome(r.as_ref().map_err(|&e| e)), ForwardOutcome::MachineOffline);

        engine.stop();
    });
}

// --- Test 3: two relays carry message, reply, receipt, offline refusal, SIGKILL, SIGTERM (relay.test.ts:247) ---

#[cfg(unix)]
fn test_two_relays_carry_a_message_the_reply_a_receipt_and_an_offline_refusal_between_two_homes() {
    run_local(async {
        let root = temp_dir("asb-relay-two-");
        let r = path_str(root.path());
        let home_a = join(&[&r, "a", "claude"]);
        let home_b = join(&[&r, "b", "claude"]);
        let sock_a = join(&[&r, "a", "s"]);
        let sock_b = join(&[&r, "b", "s"]);
        let relay_a_dir = join(&[&r, "a", "relay"]);
        let relay_b_dir = join(&[&r, "b", "relay"]);
        for d in [join(&[&home_a, "sessions"]), join(&[&home_b, "sessions"]), sock_a.clone(), sock_b.clone()] {
            make_dir(&d);
        }

        #[derive(Default)]
        struct EngineState {
            offline: bool,
            unknown: bool,
            hidden: bool,
            list_reads: usize,
            other_port: Option<u16>,
            other_token: Option<String>,
        }
        let st_a = Rc::new(RefCell::new(EngineState::default()));
        let st_b = Rc::new(RefCell::new(EngineState { hidden: true, ..EngineState::default() }));

        let make_engine = |mid: &'static str,
                           mname: &'static str,
                           other_mid: &'static str,
                           other_name: &'static str,
                           cfg_dir: String,
                           state: Rc<RefCell<EngineState>>| async move {
            FakeHttpServer::start(Rc::new(move |_m, target, tok, body| {
                let cfg = cfg_dir.clone();
                let st = Rc::clone(&state);
                let target = target.to_owned();
                let tok = tok.to_owned();
                Box::pin(async move {
                    if tok != SOURCE_TOKEN {
                        return (403, String::new());
                    }
                    if target == "/api/relay/homes" {
                        return (
                            200,
                            json!({ "machineId": mid, "machineName": mname, "homes": [{ "path": cfg, "remoteClaude": "auto", "hasRemoteControl": false }] }).to_string(),
                        );
                    }
                    if target == "/api/relay/remote-peers" {
                        let (hidden, other) = {
                            let mut s = st.borrow_mut();
                            s.list_reads += 1;
                            (s.hidden, s.other_port.zip(s.other_token.clone()))
                        };
                        if hidden || other.is_none() {
                            return (200, r#"{"peers":[]}"#.into());
                        }
                        let (op, ot) = other.unwrap();
                        let (_, val) = http_json(op, "GET", "/peers", Some(&ot), None, None).await;
                        let peers: Vec<Value> = val["peers"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|mut p| {
                                p["machineId"] = json!(other_mid);
                                p["machineName"] = json!(other_name);
                                p["online"] = json!(true);
                                p
                            })
                            .collect();
                        return (200, json!({ "peers": peers }).to_string());
                    }
                    let req_val: Value = serde_json::from_slice(&body).unwrap();
                    let (unknown, offline, other) = {
                        let s = st.borrow();
                        (s.unknown, s.offline, s.other_port.zip(s.other_token.clone()))
                    };
                    if unknown {
                        return (200, r#"{"ok":false,"reason":"unknown"}"#.into());
                    }
                    if offline || other.is_none() || req_val["machineId"].as_str() != Some(other_mid) {
                        return (200, r#"{"ok":false,"reason":"machine-offline"}"#.into());
                    }
                    let mut fwd = req_val.as_object().unwrap().clone();
                    fwd.remove("machineId");
                    let (op, ot) = other.unwrap();
                    let (_, reply) = http_json(op, "POST", "/deliver", Some(&ot), None, Some(&Value::Object(fwd).to_string())).await;
                    (200, reply.to_string())
                })
            }))
            .await
        };

        let engine_a = make_engine(MACHINE_A, "alpha", MACHINE_B, "beta", home_a.clone(), Rc::clone(&st_a)).await;
        let engine_b = make_engine(MACHINE_B, "beta", MACHINE_A, "alpha", home_b.clone(), Rc::clone(&st_b)).await;
        let claude = FakeAgent::spawn(&home_a, &sock_a, "claude-fixture", None, &[]).await;
        let codex = FakeAgent::spawn(&home_b, &sock_b, "codex-fixture", Some("codex-asb-bridge"), &[]).await;

        let mut relay_b = start_rust_relay(engine_b.port, &relay_b_dir, Some(250), None, &[]).await;
        st_a.borrow_mut().other_port = Some(relay_b.port);
        st_a.borrow_mut().other_token = Some(relay_b.token.clone());
        let mut relay_a = start_rust_relay(engine_a.port, &relay_a_dir, Some(500), None, &[]).await;
        st_b.borrow_mut().other_port = Some(relay_a.port);
        st_b.borrow_mut().other_token = Some(relay_a.token.clone());

        // Auth, Host, /peers, and bad /deliver checks.
        assert_eq!(http_json(relay_a.port, "GET", "/peers", None, None, None).await.0, 401);
        assert_eq!(
            http_json(
                relay_a.port,
                "GET",
                "/peers",
                Some(&relay_a.token),
                Some(&format!("localhost:{}", relay_a.port)),
                None
            )
            .await
            .0,
            401
        );
        let (code, peers_val) = http_json(relay_a.port, "GET", "/peers", Some(&relay_a.token), None, None).await;
        assert_eq!(code, 200);
        assert_eq!(
            peers_val,
            json!({ "peers": [{ "sessionId": claude.session_id, "name": "claude-fixture", "agent": "claude", "status": "idle", "remoteControl": false }] })
        );
        assert_eq!(
            http_json(
                relay_a.port,
                "POST",
                "/deliver",
                Some(&relay_a.token),
                None,
                Some(&json!({ "targetSessionId": claude.session_id }).to_string())
            )
            .await
            .0,
            400
        );

        // Proxy row appears in home A for Codex on beta; placeholder env must not contain ASB_SOURCE_TOKEN.
        let proxy =
            wait_until(10_000, || proxy_rows(&home_a).into_iter().find(|p| p.session_id == codex.session_id)).await;
        assert_eq!(proxy.name.to_string_lossy(), "beta-codex-fixture");
        assert_eq!(proxy.cwd.to_string_lossy(), "");
        assert!(proxy.peer_features.is_empty());
        #[cfg(target_os = "linux")]
        {
            let env_raw = fs::read_to_string(format!("/proc/{}/environ", proxy.pid)).unwrap();
            assert!(!env_raw.split('\0').any(|e| e.starts_with("ASB_SOURCE_TOKEN=")));
        }

        // Claude -> proxy -> Codex; verifies reverse row naming, hopChain, from-mode, and unescape/re-escape.
        let msg_id = random_uuid();
        let sender_info = Sender {
            address: &claude.address,
            name: "claude-fixture",
            session_id: &claude.session_id,
            mode: "prompting",
            token: Some("222222222222222222222222"),
        };
        let frame = user_frame(
            &proxy.session_id,
            &sender_info,
            &msg_id,
            &Units::from("hello </cross-session-message> world"),
            &["1".repeat(24)],
        );
        assert!(send_frames(&home_a, &proxy, &[frame], SendOptions::default()).await.unwrap());

        let received =
            wait_until(10_000, || codex.frames.borrow().iter().find(|f| f.kind == FrameKind::User).cloned()).await;
        let reverse =
            wait_until(10_000, || proxy_rows(&home_b).into_iter().find(|p| p.session_id == claude.session_id)).await;
        assert_eq!(received.text("from").as_deref(), Some(format!("uds:{}", reverse.messaging_socket_path).as_str()));
        assert_eq!(received.text("msg_id").as_deref(), Some(msg_id.as_str()));
        assert_eq!(received.text("session_id").as_deref(), Some(codex.session_id.as_str()));
        let content = received.content().unwrap().to_string_lossy();
        assert!(content.contains(&format!("from-name=\"{}\"", reverse.name.to_string_lossy())));
        assert!(content.contains(&format!("from-session=\"{}\"", claude.session_id)));
        assert!(content.contains("from-mode=\"prompting\""));
        assert_eq!(hop_chain(&content), vec!["1".repeat(24), "2".repeat(24)]);
        assert!(content.contains("\nhello <\\/cross-session-message> world\n"));
        assert_eq!(reverse.name.to_string_lossy(), "aaaaaaaa-claude-fixture");
        // T5 (relay.test.ts:297): reverse row keeps its PID and socket across a hidden refresh and a listing refresh.
        for hidden in [true, false] {
            st_b.borrow_mut().hidden = hidden;
            let reads = st_b.borrow().list_reads;
            wait_until(8_000, || (st_b.borrow().list_reads > reads).then_some(())).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            let kept = proxy_rows(&home_b)
                .into_iter()
                .find(|p| p.session_id == claude.session_id)
                .expect("reverse row stays after refresh");
            assert_eq!(kept.pid, reverse.pid);
            assert_eq!(kept.messaging_socket_path, reverse.messaging_socket_path);
            assert!(Path::new(&reverse.messaging_socket_path).exists());
        }

        // Reply Codex -> reverse -> Claude.
        let reply_id = random_uuid();
        let codex_sender = Sender {
            address: &codex.address,
            name: "codex-fixture",
            session_id: &codex.session_id,
            mode: "bypass",
            token: None,
        };
        let reply_frame = user_frame(&reverse.session_id, &codex_sender, &reply_id, &Units::from("the reply"), &[]);
        assert!(send_frames(&home_b, &reverse, &[reply_frame], SendOptions::default()).await.unwrap());
        let reply = wait_until(10_000, || {
            claude
                .frames
                .borrow()
                .iter()
                .find(|f| f.kind == FrameKind::User && f.text("msg_id").as_deref() == Some(reply_id.as_str()))
                .cloned()
        })
        .await;
        assert_eq!(reply.text("from").as_deref(), Some(format!("uds:{}", proxy.messaging_socket_path).as_str()));
        assert!(reply.content().unwrap().to_string_lossy().contains("\nthe reply\n"));

        // Receipt Codex -> reverse -> Claude.
        let receipt_frame = Lossless::from(json!({
            "msgV": 1, "type": "control", "msg_id": random_uuid(), "from": codex.address, "session_id": claude.session_id,
            "action": "peer_message_status", "orig_msg_id": msg_id, "status": "delivered"
        }));
        assert!(send_frames(&home_b, &reverse, &[receipt_frame], SendOptions::default()).await.unwrap());
        let receipt = wait_until(10_000, || {
            claude
                .frames
                .borrow()
                .iter()
                .find(|f| {
                    f.kind == FrameKind::MessageStatus && f.text("orig_msg_id").as_deref() == Some(msg_id.as_str())
                })
                .cloned()
        })
        .await;
        assert_eq!(receipt.text("status").as_deref(), Some("delivered"));

        // Unknown outcome -> no receipt; offline -> refused receipt with `beta is not reachable.`.
        st_a.borrow_mut().unknown = true;
        let unknown_id = random_uuid();
        let uf = user_frame(&proxy.session_id, &sender_info, &unknown_id, &Units::from("maybe"), &[]);
        assert!(send_frames(&home_a, &proxy, &[uf], SendOptions::default()).await.unwrap());
        tokio::time::sleep(Duration::from_millis(200)).await;
        st_a.borrow_mut().unknown = false;

        st_a.borrow_mut().offline = true;
        let lost_id = random_uuid();
        let lf = user_frame(&proxy.session_id, &sender_info, &lost_id, &Units::from("lost"), &[]);
        assert!(send_frames(&home_a, &proxy, &[lf], SendOptions::default()).await.unwrap());
        let refusal = wait_until(5_000, || {
            claude
                .frames
                .borrow()
                .iter()
                .find(|f| {
                    f.kind == FrameKind::MessageStatus && f.text("orig_msg_id").as_deref() == Some(lost_id.as_str())
                })
                .cloned()
        })
        .await;
        assert_eq!(refusal.text("status").as_deref(), Some("expired"));
        assert_eq!(refusal.text("status_detail").as_deref(), Some("refused"));
        assert_eq!(refusal.text("reason").as_deref(), Some("beta is not reachable."));
        assert!(!claude.frames.borrow().iter().any(
            |f| f.kind == FrameKind::MessageStatus && f.text("orig_msg_id").as_deref() == Some(unknown_id.as_str())
        ));
        st_a.borrow_mut().offline = false;

        // Beta hides alpha before shutting down alpha so no /peers call races either shutdown.
        st_b.borrow_mut().hidden = true;
        let reads = st_b.borrow().list_reads;
        wait_until(8_000, || (st_b.borrow().list_reads > reads).then_some(())).await;

        // SIGKILL relay A: placeholders exit by themselves; next relay A cleans old rows and sockets.
        let old_rows = proxy_rows(&home_a);
        let old_socks = read_dir_sorted(&relay_a_dir).unwrap();
        assert!(!old_socks.is_empty());
        relay_a.kill_and_wait();
        for row in &old_rows {
            wait_until(5_000, || pid_gone(row.pid).then_some(())).await;
        }
        assert_eq!(read_dir_sorted(&relay_a_dir).unwrap(), old_socks);

        let mut relay_a2 = start_rust_relay(engine_a.port, &relay_a_dir, Some(500), None, &[]).await;
        for row in &old_rows {
            assert!(!Path::new(&join(&[&home_a, "sessions", &format!("{}.json", row.pid)])).exists());
        }
        for f in &old_socks {
            assert!(!Path::new(&join(&[&relay_a_dir, f])).exists());
        }
        wait_until(10_000, || (proxy_rows(&home_a).len() == 1).then_some(())).await;

        // SIGTERM (sent twice to verify second signal is ignored per C-01 point 2) exits 0 and cleans rows & sockets.
        send_sig(relay_a2.child.id(), rustix::process::Signal::TERM);
        send_sig(relay_a2.child.id(), rustix::process::Signal::TERM);
        send_sig(relay_b.child.id(), rustix::process::Signal::TERM);
        assert_eq!(wait_child_exit(&mut relay_a2.child, 10_000).await.code(), Some(0));
        assert_eq!(wait_child_exit(&mut relay_b.child, 10_000).await.code(), Some(0));
        assert_eq!(
            read_dir_sorted(join(&[&home_a, "sessions"])).unwrap().into_iter().filter(|n| n.ends_with(".json")).count(),
            1
        );
        assert_eq!(
            read_dir_sorted(join(&[&home_b, "sessions"])).unwrap().into_iter().filter(|n| n.ends_with(".json")).count(),
            1
        );
        assert!(read_dir_sorted(&relay_a_dir).unwrap().is_empty());
        assert!(read_dir_sorted(&relay_b_dir).unwrap().is_empty());

        claude.close().await;
        codex.close().await;
        engine_a.stop();
        engine_b.stop();
    });
}

// --- Shared fake engine for single-machine /deliver-bound, phone, /outbox, and phoneInput tests ---

async fn start_recording_engine(
    homes: Vec<String>,
    remote_peers: Rc<RefCell<Vec<Value>>>,
    sends: Rc<RefCell<Vec<Value>>>,
    receipts: Rc<RefCell<Vec<Value>>>,
) -> FakeHttpServer {
    FakeHttpServer::start(Rc::new(move |_m, target, tok, body| {
        let homes = homes.clone();
        let remote_peers = Rc::clone(&remote_peers);
        let sends = Rc::clone(&sends);
        let receipts = Rc::clone(&receipts);
        let target = target.to_owned();
        let tok = tok.to_owned();
        Box::pin(async move {
            if tok != SOURCE_TOKEN {
                return (403, String::new());
            }
            if target == "/api/relay/homes" {
                let entries: Vec<Value> = homes
                    .into_iter()
                    .map(|path| json!({ "path": path, "remoteClaude": "auto", "hasRemoteControl": false }))
                    .collect();
                return (200, json!({ "machineId": MACHINE_A, "machineName": "alpha", "homes": entries }).to_string());
            }
            if target == "/api/relay/remote-peers" {
                return (200, json!({ "peers": *remote_peers.borrow() }).to_string());
            }
            let val: Value = serde_json::from_slice(&body).unwrap();
            if target == "/api/relay/receipt" {
                receipts.borrow_mut().push(val);
                return (200, r#"{"sent":true}"#.into());
            }
            sends.borrow_mut().push(val);
            (200, r#"{"ok":true,"outcome":"socket-written"}"#.into())
        })
    }))
    .await
}

// --- T1 (relay.test.ts:372): /deliver-bound writes one frame to the bound record only, exact receipt stays local ---

#[cfg(unix)]
fn test_deliver_bound_writes_one_frame_to_the_bound_record_only_and_receipt_stays_local() {
    run_local(async {
        for host_check in [false, true] {
            let root = temp_dir("asb-relay-bound-");
            let r = path_str(root.path());
            let home1 = join(&[&r, "h1", "claude"]);
            let home2 = join(&[&r, "h2", "claude"]);
            let s1 = join(&[&r, "h1", "s"]);
            let s2 = join(&[&r, "h2", "s"]);
            for d in [join(&[&home1, "sessions"]), join(&[&home2, "sessions"]), s1.clone(), s2.clone()] {
                make_dir(&d);
            }

            let sends: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
            let receipts: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
            let engine = start_recording_engine(
                vec![home1.clone(), home2.clone()],
                Rc::new(RefCell::new(Vec::new())),
                Rc::clone(&sends),
                Rc::clone(&receipts),
            )
            .await;

            let first = FakeAgent::spawn(&home1, &s1, "cli-one", Some("cli"), &[]).await;
            let second = FakeAgent::spawn(&home2, &s2, "cli-two", Some("cli"), &[]).await;
            let third = FakeAgent::spawn(&home1, &s1, "cli-three", Some("cli"), &[]).await;
            // Same session UUID in two homes, as two config profiles can have.
            let twin_path = join(&[&home2, "sessions", &format!("{}.json", second.pid)]);
            let mut twin_row: Value = serde_json::from_str(&fs::read_to_string(&twin_path).unwrap()).unwrap();
            twin_row["sessionId"] = json!(first.session_id);
            fs::write(&twin_path, twin_row.to_string()).unwrap();

            let host_session_id = format!("local_{}", random_uuid());
            if host_check {
                let first_path = join(&[&home1, "sessions", &format!("{}.json", first.pid)]);
                let mut first_row: Value = serde_json::from_str(&fs::read_to_string(&first_path).unwrap()).unwrap();
                first_row["hostSessionId"] = json!(host_session_id);
                fs::write(&first_path, first_row.to_string()).unwrap();
            }

            let h1_real = path_str(&fs::canonicalize(join(&[&home1, "sessions"])).unwrap());
            let h2_real = path_str(&fs::canonicalize(join(&[&home2, "sessions"])).unwrap());
            let mut relay = start_rust_relay(engine.port, &join(&[&r, "relay"]), None, Some("linux"), &[]).await;

            let sender_sid = random_uuid();
            let sender = json!({
                "machineId": MACHINE_B, "sessionId": sender_sid, "name": "codex-task",
                "mode": "prompting", "agent": "codex"
            });
            let msg_id = random_uuid();
            let base_binding = |mid: &str, exp: i64| {
                let mut b = json!({
                    "registryHome": h1_real, "runtimeSessionId": first.session_id, "pid": first.pid,
                    "procStart": first.proc_start, "messagingSocketPath": first.socket_path,
                    "msgId": mid, "expiresAtMs": exp
                });
                if host_check {
                    b["hostSessionId"] = json!(host_session_id);
                }
                b
            };
            let future_exp = (js::now_ms() + 10_000) as i64;
            let msg_obj = |id: &str| json!({ "msgId": id, "text": "exact hello", "hopChain": [] });

            // Each mismatched binding field gives target-changed.
            let mut changed_fields: Vec<(&str, Value)> = vec![
                ("pid", json!(first.pid + 100_000)),
                ("procStart", json!("other")),
                ("messagingSocketPath", json!("/tmp/other.sock")),
                ("runtimeSessionId", json!(random_uuid())),
                ("registryHome", json!(h2_real)),
                ("registryHome", json!("/tmp/none/sessions")),
                ("msgId", json!(random_uuid())),
            ];
            if host_check {
                changed_fields.push(("hostSessionId", json!(format!("local_{}", random_uuid()))));
            }
            for (field, val) in changed_fields {
                let mut b = base_binding(&msg_id, future_exp);
                b[field] = val;
                let (code, res) = http_json(
                    relay.port,
                    "POST",
                    "/deliver-bound",
                    Some(&relay.token),
                    None,
                    Some(&json!({ "binding": b, "sender": sender, "message": msg_obj(&msg_id) }).to_string()),
                )
                .await;
                assert_eq!(code, 200, "host_check={host_check} field={field}");
                assert_eq!(res, json!({ "outcome": "not-sent", "reason": "target-changed" }), "field={field}");
            }

            // Expired binding -> binding-expired.
            let (_, res) = http_json(
                relay.port,
                "POST",
                "/deliver-bound",
                Some(&relay.token),
                None,
                Some(
                    &json!({
                        "binding": base_binding(&msg_id, (js::now_ms() - 1) as i64),
                        "sender": sender,
                        "message": msg_obj(&msg_id)
                    })
                    .to_string(),
                ),
            )
            .await;
            assert_eq!(res, json!({ "outcome": "not-sent", "reason": "binding-expired" }));

            // Strict 400 checks: extra key, missing message, null.
            for bad_body in [
                json!({ "binding": base_binding(&msg_id, future_exp), "sender": sender, "message": msg_obj(&msg_id), "extra": 1 }),
                json!({ "binding": base_binding(&msg_id, future_exp), "sender": sender }),
                Value::Null,
            ] {
                assert_eq!(
                    http_json(
                        relay.port,
                        "POST",
                        "/deliver-bound",
                        Some(&relay.token),
                        None,
                        Some(&bad_body.to_string())
                    )
                    .await
                    .0,
                    400
                );
            }
            assert!(first.frames.borrow().is_empty());
            assert!(second.frames.borrow().is_empty());

            // Exact delivery succeeds -> exactly one frame on `first`, none on `second`.
            let (_, res) = http_json(
                relay.port,
                "POST",
                "/deliver-bound",
                Some(&relay.token),
                None,
                Some(
                    &json!({
                        "binding": base_binding(&msg_id, future_exp),
                        "sender": sender,
                        "message": msg_obj(&msg_id)
                    })
                    .to_string(),
                ),
            )
            .await;
            assert_eq!(res, json!({ "outcome": "submitted" }));
            let received =
                wait_until(5_000, || first.frames.borrow().iter().find(|f| f.kind == FrameKind::User).cloned()).await;
            let reverse =
                wait_until(5_000, || proxy_rows(&home1).into_iter().find(|p| p.session_id == sender_sid)).await;
            assert_eq!(received.text("msg_id").as_deref(), Some(msg_id.as_str()));
            assert_eq!(received.text("session_id").as_deref(), Some(first.session_id.as_str()));
            assert_eq!(
                received.text("from").as_deref(),
                Some(format!("uds:{}", reverse.messaging_socket_path).as_str())
            );
            let content = received.content().unwrap().to_string_lossy();
            assert!(content.contains(&format!("from-name=\"{}\"", reverse.name.to_string_lossy())));
            assert!(content.contains("\nexact hello\n"));
            assert_eq!(first.frames.borrow().len(), 1);
            assert!(second.frames.borrow().is_empty());

            // v1 `/deliver` fails because two homes have the session ID.
            let (_, v1_res) = http_json(
                relay.port,
                "POST",
                "/deliver",
                Some(&relay.token),
                None,
                Some(&json!({ "targetSessionId": first.session_id, "sender": sender, "message": msg_obj(&random_uuid()) }).to_string()),
            )
            .await;
            assert_eq!(v1_res, json!({ "ok": false, "reason": "target-unavailable" }));

            // Exact receipt from bound target goes to /api/relay/receipt only.
            let make_receipt = |fields: Value, from: &str| {
                let mut obj = json!({
                    "msgV": 1, "type": "control", "msg_id": random_uuid(),
                    "from": from, "session_id": sender_sid, "action": "peer_message_status"
                });
                if let Value::Object(map) = fields {
                    for (k, v) in map {
                        obj[k] = v;
                    }
                }
                Lossless::from(obj)
            };
            assert!(
                send_frames(
                    &home1,
                    &reverse,
                    &[make_receipt(json!({ "orig_msg_id": msg_id, "status": "delivered" }), &first.address)],
                    SendOptions::default(),
                )
                .await
                .unwrap()
            );
            wait_until(5_000, || (!receipts.borrow().is_empty()).then_some(())).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(
                *receipts.borrow(),
                vec![json!({
                    "machineId": MACHINE_B,
                    "control": { "action": "peer_message_status", "orig_msg_id": msg_id, "status": "delivered" }
                })]
            );
            assert!(sends.borrow().is_empty());

            // Another agent writes the same ID to the reverse row: no call at all.
            assert!(
                send_frames(
                    &home1,
                    &reverse,
                    &[make_receipt(json!({ "orig_msg_id": msg_id, "status": "denied" }), &third.address)],
                    SendOptions::default(),
                )
                .await
                .unwrap()
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
            assert_eq!(receipts.borrow().len(), 1);
            assert!(sends.borrow().is_empty());

            // Mixed frame: exact ID goes to /api/relay/receipt, legacy ID goes to /api/relay/send.
            let other_id = random_uuid();
            assert!(
                send_frames(
                    &home1,
                    &reverse,
                    &[make_receipt(
                        json!({
                            "orig_msg_id": other_id, "status": "dropped",
                            "drop_reason": "queue-full", "dropped_msg_ids": [msg_id, other_id]
                        }),
                        &first.address,
                    )],
                    SendOptions::default(),
                )
                .await
                .unwrap()
            );
            wait_until(5_000, || (receipts.borrow().len() >= 2 && !sends.borrow().is_empty()).then_some(())).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(receipts.borrow().len(), 2);
            assert_eq!(
                receipts.borrow()[1],
                json!({
                    "machineId": MACHINE_B,
                    "control": {
                        "action": "peer_message_status", "orig_msg_id": msg_id, "status": "dropped",
                        "drop_reason": "queue-full", "dropped_msg_ids": [msg_id]
                    }
                })
            );
            assert_eq!(sends.borrow().len(), 1);
            assert_eq!(sends.borrow()[0]["machineId"], json!(MACHINE_B));
            assert_eq!(sends.borrow()[0]["targetSessionId"], json!(sender_sid));
            assert_eq!(sends.borrow()[0]["control"]["orig_msg_id"], json!(other_id));
            assert_eq!(sends.borrow()[0]["control"]["dropped_msg_ids"], json!([other_id]));

            // A new user message from the target goes on the legacy path.
            let target_sender = Sender {
                address: &first.address,
                name: "cli-one",
                session_id: &first.session_id,
                mode: "prompting",
                token: None,
            };
            let reply_frame =
                user_frame(&reverse.session_id, &target_sender, &random_uuid(), &Units::from("answer"), &[]);
            assert!(send_frames(&home1, &reverse, &[reply_frame], SendOptions::default()).await.unwrap());
            wait_until(5_000, || (sends.borrow().len() >= 2).then_some(())).await;
            assert_eq!(sends.borrow()[1]["message"]["text"], json!("answer"));

            // Receipt arriving immediately inside the 150 ms write flush is still exact.
            let fast_id = random_uuid();
            let fast_body = json!({
                "binding": base_binding(&fast_id, (js::now_ms() + 10_000) as i64),
                "sender": sender,
                "message": msg_obj(&fast_id)
            })
            .to_string();
            let rport = relay.port;
            let rtok = relay.token.clone();
            let pending = spawn_local(async move {
                http_json(rport, "POST", "/deliver-bound", Some(&rtok), None, Some(&fast_body)).await
            });
            wait_until(2_000, || {
                first
                    .frames
                    .borrow()
                    .iter()
                    .any(|f| f.kind == FrameKind::User && f.text("msg_id").as_deref() == Some(fast_id.as_str()))
                    .then_some(())
            })
            .await;
            assert!(
                send_frames(
                    &home1,
                    &reverse,
                    &[make_receipt(json!({ "orig_msg_id": fast_id, "status": "delivered" }), &first.address)],
                    SendOptions::default(),
                )
                .await
                .unwrap()
            );
            let (_, fast_res) = pending.await.unwrap();
            assert_eq!(fast_res, json!({ "outcome": "submitted" }));
            wait_until(5_000, || (receipts.borrow().len() >= 3).then_some(())).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(receipts.borrow().len(), 3);
            assert_eq!(
                receipts.borrow()[2],
                json!({
                    "machineId": MACHINE_B,
                    "control": { "action": "peer_message_status", "orig_msg_id": fast_id, "status": "delivered" }
                })
            );
            assert_eq!(sends.borrow().len(), 2);

            relay.kill_and_wait();
            first.close().await;
            second.close().await;
            third.close().await;
            engine.stop();
        }
    });
}

// --- T2 (relay.test.ts:496): /deliver-bound from Phone is write-only except for exact agy drop receipts ---

#[cfg(unix)]
fn test_deliver_bound_from_phone_is_write_only_except_for_exact_agy_drop_receipts() {
    run_local(async {
        for entrypoint in ["cli", "agy-asb-bridge"] {
            let root = temp_dir("asb-relay-phone-");
            let r = path_str(root.path());
            let home1 = join(&[&r, "claude"]);
            let s1 = join(&[&r, "s"]);
            make_dir(&join(&[&home1, "sessions"]));
            make_dir(&s1);

            let sends: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
            let receipts: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
            let engine = start_recording_engine(
                vec![home1.clone()],
                Rc::new(RefCell::new(Vec::new())),
                Rc::clone(&sends),
                Rc::clone(&receipts),
            )
            .await;

            let target = FakeAgent::spawn(&home1, &s1, "cli-one", Some(entrypoint), &[]).await;
            let h1_real = path_str(&fs::canonicalize(join(&[&home1, "sessions"])).unwrap());
            let mut relay = start_rust_relay(engine.port, &join(&[&r, "relay"]), None, Some("linux"), &[]).await;

            let make_phone = |sid: &str, name: &str| json!({ "machineId": MACHINE_A, "sessionId": sid, "name": name, "mode": "unknown", "agent": "phone" });
            let make_binding = |id: &str| {
                json!({
                    "registryHome": h1_real, "runtimeSessionId": target.session_id, "pid": target.pid,
                    "procStart": target.proc_start, "messagingSocketPath": target.socket_path,
                    "msgId": id, "expiresAtMs": (js::now_ms() + 10_000) as i64
                })
            };

            // First phone sender: name `user`, no `from-mode=`.
            let first_sid = random_uuid();
            let first_id = random_uuid();
            let (_, res) = http_json(
                relay.port,
                "POST",
                "/deliver-bound",
                Some(&relay.token),
                None,
                Some(
                    &json!({
                        "binding": make_binding(&first_id),
                        "sender": make_phone(&first_sid, "user"),
                        "message": { "msgId": first_id, "text": "yes", "hopChain": [] }
                    })
                    .to_string(),
                ),
            )
            .await;
            assert_eq!(res, json!({ "outcome": "submitted" }));
            let frame = wait_until(5_000, || {
                target
                    .frames
                    .borrow()
                    .iter()
                    .find(|f| f.kind == FrameKind::User && f.text("msg_id").as_deref() == Some(first_id.as_str()))
                    .cloned()
            })
            .await;
            let first_row =
                wait_until(5_000, || proxy_rows(&home1).into_iter().find(|p| p.session_id == first_sid)).await;
            assert_eq!(first_row.name.to_string_lossy(), "user");
            let content = frame.content().unwrap().to_string_lossy();
            assert!(content.contains("from-name=\"user\""));
            assert!(!content.contains("from-mode="));
            assert!(content.contains("\nyes\n"));

            // Second phone sender in the same home: `user-2` in row and frame.
            let second_sid = random_uuid();
            let second_id = random_uuid();
            let (_, res) = http_json(
                relay.port,
                "POST",
                "/deliver-bound",
                Some(&relay.token),
                None,
                Some(
                    &json!({
                        "binding": make_binding(&second_id),
                        "sender": make_phone(&second_sid, "user"),
                        "message": { "msgId": second_id, "text": "no", "hopChain": [] }
                    })
                    .to_string(),
                ),
            )
            .await;
            assert_eq!(res, json!({ "outcome": "submitted" }));
            let second_row =
                wait_until(5_000, || proxy_rows(&home1).into_iter().find(|p| p.session_id == second_sid)).await;
            assert_eq!(second_row.name.to_string_lossy(), "user-2");
            let second_frame = wait_until(5_000, || {
                target
                    .frames
                    .borrow()
                    .iter()
                    .find(|f| f.kind == FrameKind::User && f.text("msg_id").as_deref() == Some(second_id.as_str()))
                    .cloned()
            })
            .await;
            assert!(second_frame.content().unwrap().to_string_lossy().contains("from-name=\"user-2\""));
            let sent_before = sends.borrow().len();

            // Connector keeps its name.
            let conn_sid = random_uuid();
            let conn_id = random_uuid();
            let conn_name = "Claude connector (user)";
            let (_, res) = http_json(
                relay.port,
                "POST",
                "/deliver-bound",
                Some(&relay.token),
                None,
                Some(
                    &json!({
                        "binding": make_binding(&conn_id),
                        "sender": make_phone(&conn_sid, conn_name),
                        "message": { "msgId": conn_id, "text": "account message", "hopChain": [] }
                    })
                    .to_string(),
                ),
            )
            .await;
            assert_eq!(res, json!({ "outcome": "submitted" }));
            let conn_row =
                wait_until(5_000, || proxy_rows(&home1).into_iter().find(|p| p.session_id == conn_sid)).await;
            assert_eq!(conn_row.name.to_string_lossy(), conn_name);

            // Phone row ignores user frames, delivered receipts, unrelated drops, and (for cli) exact drops.
            let target_sender = Sender {
                address: &target.address,
                name: "cli-one",
                session_id: &target.session_id,
                mode: "prompting",
                token: None,
            };
            let reply_frame =
                user_frame(&first_row.session_id, &target_sender, &random_uuid(), &Units::from("answer"), &[]);
            assert!(send_frames(&home1, &first_row, &[reply_frame], SendOptions::default()).await.unwrap());
            let delivered = Lossless::from(json!({
                "msgV": 1, "type": "control", "msg_id": random_uuid(), "from": target.address,
                "session_id": first_sid, "action": "peer_message_status",
                "orig_msg_id": first_id, "status": "delivered"
            }));
            assert!(send_frames(&home1, &first_row, &[delivered], SendOptions::default()).await.unwrap());
            let drop_frame = |orig: &str, reason: &str| {
                Lossless::from(json!({
                    "msgV": 1, "type": "control", "msg_id": random_uuid(), "from": target.address,
                    "session_id": first_sid, "action": "peer_message_status",
                    "orig_msg_id": orig, "status": "dropped", "drop_reason": reason
                }))
            };
            assert!(
                send_frames(
                    &home1,
                    &first_row,
                    &[
                        drop_frame(&second_id, "paste-unverified"),
                        drop_frame(&first_id, "queue-full"),
                        drop_frame(&first_id, "paste-unverified"),
                    ],
                    SendOptions::default(),
                )
                .await
                .unwrap()
            );
            if entrypoint == "agy-asb-bridge" {
                wait_until(5_000, || (!receipts.borrow().is_empty()).then_some(())).await;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(sends.borrow().len(), sent_before);
            if entrypoint == "agy-asb-bridge" {
                assert_eq!(
                    *receipts.borrow(),
                    vec![json!({
                        "machineId": MACHINE_A,
                        "control": {
                            "action": "peer_message_status", "status": "dropped",
                            "orig_msg_id": first_id, "drop_reason": "paste-unverified"
                        }
                    })]
                );
            } else {
                assert!(receipts.borrow().is_empty());
            }

            // A non-phone Codex sender row still forwards user messages to /api/relay/send.
            let codex_sid = random_uuid();
            let codex_id = random_uuid();
            let codex_sender = json!({
                "machineId": MACHINE_B, "sessionId": codex_sid, "name": "codex-task",
                "mode": "prompting", "agent": "codex"
            });
            let (_, res) = http_json(
                relay.port,
                "POST",
                "/deliver-bound",
                Some(&relay.token),
                None,
                Some(
                    &json!({
                        "binding": make_binding(&codex_id),
                        "sender": codex_sender,
                        "message": { "msgId": codex_id, "text": "plain", "hopChain": [] }
                    })
                    .to_string(),
                ),
            )
            .await;
            assert_eq!(res, json!({ "outcome": "submitted" }));
            let codex_row =
                wait_until(5_000, || proxy_rows(&home1).into_iter().find(|p| p.session_id == codex_sid)).await;
            assert_eq!(codex_row.name.to_string_lossy(), format!("{}-codex-task", &MACHINE_B[..8]));
            let fwd_sender = Sender {
                address: &target.address,
                name: "cli-one",
                session_id: &target.session_id,
                mode: "bypass",
                token: None,
            };
            let fwd_frame =
                user_frame(&codex_row.session_id, &fwd_sender, &random_uuid(), &Units::from("the reply"), &[]);
            assert!(send_frames(&home1, &codex_row, &[fwd_frame], SendOptions::default()).await.unwrap());
            let forwarded = wait_until(5_000, || {
                sends.borrow().iter().find(|s| s["message"]["text"] == json!("the reply")).cloned()
            })
            .await;
            assert_eq!(forwarded["machineId"], json!(MACHINE_B));
            assert_eq!(forwarded["targetSessionId"], json!(codex_sid));

            relay.kill_and_wait();
            target.close().await;
            engine.stop();
        }
    });
}

// --- T3 (relay.test.ts:586): /outbox writes exact receipt to receiver outbox and checks body strictly ---

#[cfg(unix)]
fn test_outbox_writes_the_receipt_of_an_exact_member_send_and_checks_its_body_strictly() {
    run_local(async {
        let root = temp_dir("asb-relay-outbox-");
        let r = path_str(root.path());
        let home1 = join(&[&r, "claude"]);
        let sock_dir = join(&[&r, "s"]);
        make_dir(&join(&[&home1, "sessions"]));
        make_dir(&sock_dir);

        let engine = start_recording_engine(
            vec![],
            Rc::new(RefCell::new(Vec::new())),
            Rc::new(RefCell::new(Vec::new())),
            Rc::new(RefCell::new(Vec::new())),
        )
        .await;

        struct TestOutbox(Rc<RefCell<Vec<ExactReceipt>>>);
        impl OutboundHandlers for TestOutbox {
            fn can_write(&self, _frames: &[Frame]) -> io::Result<bool> {
                Ok(true)
            }
            fn on_request(&self) -> io::Result<()> {
                Ok(())
            }
            fn on_receipt(&self, receipt: &ExactReceipt) -> io::Result<usize> {
                self.0.borrow_mut().push(receipt.clone());
                Ok(1)
            }
        }
        let got_outbox: Rc<RefCell<Vec<ExactReceipt>>> = Rc::new(RefCell::new(Vec::new()));
        let out_srv = outbound_server(
            &join(&[&sock_dir, "r.out"]),
            &home1,
            "uds:/dev/null",
            None,
            Rc::new(TestOutbox(Rc::clone(&got_outbox))),
        )
        .unwrap();

        let mut relay = start_rust_relay(engine.port, &join(&[&r, "relay"]), None, Some("linux"), &[]).await;
        let runtime_sid = random_uuid();
        let receipt_msg_id = random_uuid();
        let reference = format!("asb:1/{MACHINE_B}/x");
        let exact_receipt = json!({
            "runtimeSessionId": runtime_sid,
            "pid": 4242,
            "procStart": "4242000",
            "reference": reference,
            "msgIds": [receipt_msg_id],
            "status": "delivered"
        });
        let valid_body = json!({
            "configDir": home1,
            "messagingSocketPath": join(&[&sock_dir, "r.sock"]),
            "request": { "exactReceipt": exact_receipt }
        });

        let mut with_extra = valid_body.clone();
        with_extra["extra"] = json!(1);
        let mut receipt_with_text = exact_receipt.clone();
        receipt_with_text["text"] = json!("hello");
        for bad in [
            with_extra,
            json!({ "configDir": "claude", "messagingSocketPath": join(&[&sock_dir, "r.sock"]), "request": { "exactReceipt": exact_receipt } }),
            json!({ "configDir": home1, "messagingSocketPath": join(&[&sock_dir, "r.sock"]), "request": {} }),
            json!({ "configDir": home1, "messagingSocketPath": join(&[&sock_dir, "r.sock"]), "request": { "exactReceipt": exact_receipt, "frames": [] } }),
            json!({ "configDir": home1, "messagingSocketPath": "", "request": { "exactReceipt": exact_receipt } }),
            json!({ "configDir": home1, "messagingSocketPath": join(&[&sock_dir, "r.sock"]), "request": { "exactReceipt": receipt_with_text } }),
            Value::Null,
        ] {
            assert_eq!(
                http_json(relay.port, "POST", "/outbox", Some(&relay.token), None, Some(&bad.to_string())).await.0,
                400,
                "expected 400 for {bad}"
            );
        }
        assert!(got_outbox.borrow().is_empty());

        let (code, ob_ok) =
            http_json(relay.port, "POST", "/outbox", Some(&relay.token), None, Some(&valid_body.to_string())).await;
        assert_eq!(code, 200);
        assert_eq!(ob_ok, json!({ "applied": 1 }));
        assert_eq!(
            *got_outbox.borrow(),
            vec![ExactReceipt {
                runtime_session_id: runtime_sid,
                pid: 4242.0,
                proc_start: "4242000".into(),
                reference,
                msg_ids: vec![receipt_msg_id],
                status: "delivered".into(),
                status_detail: None,
                reason: None,
                drop_reason: None,
            }]
        );

        let (_, ob_miss) = http_json(
            relay.port,
            "POST",
            "/outbox",
            Some(&relay.token),
            None,
            Some(
                &json!({
                    "configDir": home1,
                    "messagingSocketPath": join(&[&sock_dir, "missing.sock"]),
                    "request": { "exactReceipt": exact_receipt }
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(ob_miss, json!({ "outcome": "not-sent" }));
        assert_eq!(got_outbox.borrow().len(), 1);

        relay.kill_and_wait();
        out_srv.close().await.unwrap();
        engine.stop();
    });
}

// --- T4 (relay.test.ts:627): /deliver-bound with phoneInput for OpenCode, Codex, agy, and Claude ---

#[cfg(unix)]
fn test_deliver_bound_with_phone_input_sends_phone_input_a_native_line_or_a_peer_message() {
    run_local(async {
        let root = temp_dir("asb-relay-phone-input-");
        let r = path_str(root.path());
        let home1 = join(&[&r, "claude"]);
        let s1 = join(&[&r, "s"]);
        make_dir(&join(&[&home1, "sessions"]));
        make_dir(&s1);

        let engine = start_recording_engine(
            vec![home1.clone()],
            Rc::new(RefCell::new(Vec::new())),
            Rc::new(RefCell::new(Vec::new())),
            Rc::new(RefCell::new(Vec::new())),
        )
        .await;

        let bridge_targets = [
            FakeAgent::spawn(&home1, &s1, "oc-1", Some("opencode-asb-bridge"), &["phone-input"]).await,
            FakeAgent::spawn(&home1, &s1, "cx-1", Some("codex-asb-bridge"), &["phone-input"]).await,
            FakeAgent::spawn(&home1, &s1, "ag-1", Some("agy-asb-bridge"), &["phone-input"]).await,
        ];
        let claude_unavailable = FakeAgent::spawn(&home1, &s1, "cl-unavailable", Some("cli"), &[]).await;
        #[cfg(target_os = "linux")]
        let mut claude_native = {
            let exe = path_str(own_program().expect("own_program"));
            let child = Command::new(&exe)
                .args(["--stream-json-echo", "--input-format", "stream-json"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            FakeAgent::spawn_with_child(&home1, &s1, "cl-native", Some("cli"), &[], Some(child)).await
        };

        let h1_real = path_str(&fs::canonicalize(join(&[&home1, "sessions"])).unwrap());
        let mut relay = start_rust_relay(engine.port, &join(&[&r, "relay"]), None, Some("linux"), &[]).await;
        let sender = json!({ "machineId": MACHINE_A, "sessionId": random_uuid(), "name": "user", "mode": "unknown", "agent": "phone" });

        let call_bound = |port: u16, token: String, target: &FakeAgent, text: &str, phone_input: &str| {
            let msg_id = random_uuid();
            let body = json!({
                "binding": {
                    "registryHome": h1_real, "runtimeSessionId": target.session_id, "pid": target.pid,
                    "procStart": target.proc_start, "messagingSocketPath": target.socket_path,
                    "msgId": msg_id, "expiresAtMs": (js::now_ms() + 10_000) as i64
                },
                "sender": sender,
                "message": { "msgId": msg_id, "text": text, "hopChain": [] },
                "phoneInput": phone_input
            })
            .to_string();
            async move {
                let (_, reply) = http_json(port, "POST", "/deliver-bound", Some(&token), None, Some(&body)).await;
                (msg_id, reply)
            }
        };

        // OpenCode, Codex, and agy targets receive exactly one phone-input frame with raw text and no mac/expires_at.
        for target in &bridge_targets {
            let (msg_id, reply) =
                call_bound(relay.port, relay.token.clone(), target, "fallback text", "raw phone text").await;
            assert_eq!(reply, json!({ "outcome": "submitted" }));
            let frame = wait_until(5_000, || {
                target
                    .frames
                    .borrow()
                    .iter()
                    .find(|f| f.kind == FrameKind::PhoneInput && f.text("msg_id").as_deref() == Some(msg_id.as_str()))
                    .cloned()
            })
            .await;
            assert_eq!(frame.value().get("msgV"), Some(&Lossless::Number(1.0)));
            assert_eq!(frame.text("type").as_deref(), Some("phone-input"));
            assert_eq!(frame.text("msg_id").as_deref(), Some(msg_id.as_str()));
            assert_eq!(frame.text("session_id").as_deref(), Some(target.session_id.as_str()));
            assert_eq!(frame.text("text").as_deref(), Some("raw phone text"));
            assert_eq!(target.frames.borrow().len(), 1);
            assert!(frame.value().get("mac").is_none());
            assert!(frame.value().get("expires_at").is_none());
        }

        // A Claude target that takes no typing gets one unlabeled peer message from `user`.
        let (msg_id, reply) =
            call_bound(relay.port, relay.token.clone(), &claude_unavailable, "peer text", "raw phone text").await;
        assert_eq!(reply, json!({ "outcome": "submitted" }));
        let frame = wait_until(5_000, || {
            let frames = claude_unavailable.frames.borrow();
            frames.iter().find(|frame| frame.text("msg_id").as_deref() == Some(msg_id.as_str())).cloned()
        })
        .await;
        let content = frame.content().unwrap().to_string_lossy();
        assert!(content.contains("from-name=\"user\"") && content.contains("\nraw phone text\n"), "{content}");
        assert!(!content.contains("[Sent from"), "{content}");
        assert_eq!(claude_unavailable.frames.borrow().len(), 1);

        // Linux Claude target with `--input-format stream-json` receives the native JSON line and no socket frame.
        #[cfg(target_os = "linux")]
        {
            let (_, reply) =
                call_bound(relay.port, relay.token.clone(), &claude_native, "fallback text", "native claude text")
                    .await;
            assert_eq!(reply, json!({ "outcome": "submitted" }));
            let mut received = String::new();
            claude_native.child.as_mut().unwrap().stdout.take().unwrap().read_to_string(&mut received).unwrap();
            assert_eq!(received, claude_input_line(&Units::from("native claude text")));
            assert!(claude_native.frames.borrow().is_empty());
            claude_native.close().await;
        }

        relay.kill_and_wait();
        for target in bridge_targets {
            target.close().await;
        }
        claude_unavailable.close().await;
        engine.stop();
    });
}

// --- Windows-mode fallback (relay.test.ts:709): unlabeled peer message when Claude has no native input ---

#[cfg(unix)]
fn test_deliver_bound_with_phone_input_on_windows_mode_sends_unlabeled_peer_message() {
    run_local(async {
        let root = temp_dir("asb-relay-labeled-");
        let r = path_str(root.path());
        let home1 = join(&[&r, "claude"]);
        let s1 = join(&[&r, "s"]);
        make_dir(&join(&[&home1, "sessions"]));
        make_dir(&s1);

        let engine = start_recording_engine(
            vec![home1.clone()],
            Rc::new(RefCell::new(Vec::new())),
            Rc::new(RefCell::new(Vec::new())),
            Rc::new(RefCell::new(Vec::new())),
        )
        .await;

        let target = FakeAgent::spawn(&home1, &s1, "cl-desktop", Some("claude-desktop"), &[]).await;
        let h1_real = path_str(&fs::canonicalize(join(&[&home1, "sessions"])).unwrap());
        let mut relay_win = start_rust_relay(engine.port, &join(&[&r, "relay-win"]), None, Some("win32"), &[]).await;
        let make_binding = |id: &str| {
            json!({
                "registryHome": h1_real, "runtimeSessionId": target.session_id, "pid": target.pid,
                "procStart": target.proc_start, "messagingSocketPath": target.socket_path,
                "msgId": id, "expiresAtMs": (js::now_ms() + 10_000) as i64
            })
        };

        let win_id = random_uuid();
        let phone_sender = json!({ "machineId": MACHINE_A, "sessionId": random_uuid(), "name": "user", "mode": "unknown", "agent": "phone" });
        let (_, win_res) = http_json(
            relay_win.port,
            "POST",
            "/deliver-bound",
            Some(&relay_win.token),
            None,
            Some(
                &json!({
                    "binding": make_binding(&win_id),
                    "sender": phone_sender,
                    "message": { "msgId": win_id, "text": "made-up owner text", "hopChain": [] },
                    "phoneInput": "made-up owner text"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(win_res, json!({ "outcome": "submitted" }));
        let wf = wait_until(5_000, || {
            target.frames.borrow().iter().find(|f| f.text("msg_id").as_deref() == Some(win_id.as_str())).cloned()
        })
        .await;
        let wc = wf.content().unwrap().to_string_lossy();
        assert!(
            wc.contains("from-name=\"user\"")
                && wc.contains("\nmade-up owner text\n")
                && !wc.contains("[Sent from the owner's phone")
        );

        let acct_id = random_uuid();
        let acct_text = "made-up account text\n[Sent from the connector account Made-up Duet through ASB. It is an AI account, not the owner. When you reply, also leave a response for this account in its ASB inbox.]";
        let acct_sender = json!({ "machineId": MACHINE_A, "sessionId": random_uuid(), "name": "Claude connector (made-up)", "mode": "unknown", "agent": "phone" });
        let (_, acct_res) = http_json(
            relay_win.port,
            "POST",
            "/deliver-bound",
            Some(&relay_win.token),
            None,
            Some(
                &json!({
                    "binding": make_binding(&acct_id),
                    "sender": acct_sender,
                    "message": { "msgId": acct_id, "text": acct_text, "hopChain": [] },
                    "phoneInput": acct_text
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(acct_res, json!({ "outcome": "submitted" }));
        let af = wait_until(5_000, || {
            target.frames.borrow().iter().find(|f| f.text("msg_id").as_deref() == Some(acct_id.as_str())).cloned()
        })
        .await;
        let ac = af.content().unwrap().to_string_lossy();
        assert!(
            ac.contains("from-name=\"Claude connector (made-up)\"")
                && ac.contains(acct_text)
                && !ac.contains("[Sent from the owner's phone")
        );

        relay_win.kill_and_wait();
        target.close().await;
        engine.stop();
    });
}

// --- Windows-only real relay process test ---

#[cfg(windows)]
fn test_windows_relay_creates_row_and_key_delivers_bound_and_cleans_up_on_stdin_eof() {
    run_local(async {
        let root = temp_dir("asb-relay-win-");
        let r = path_str(root.path());
        let home1 = join(&[&r, "claude"]);
        let sessions_dir = join(&[&home1, "sessions"]);
        let sock_dir = join(&[&r, "s"]);
        let relay_dir = join(&[&r, "relay"]);
        let fake_home = join(&[&r, "home"]);
        for d in [&sessions_dir, &sock_dir, &relay_dir, &fake_home] {
            make_dir(d);
        }

        let remote_sid = random_uuid();
        let remote_peers = Rc::new(RefCell::new(vec![json!({
            "machineId": MACHINE_B,
            "machineName": "beta",
            "online": true,
            "sessionId": remote_sid,
            "name": "codex-task",
            "agent": "codex",
            "status": "idle",
            "remoteControl": false
        })]));
        let engine = start_recording_engine(
            vec![home1.clone()],
            remote_peers,
            Rc::new(RefCell::new(Vec::new())),
            Rc::new(RefCell::new(Vec::new())),
        )
        .await;

        let target = FakeAgent::spawn(&home1, &sock_dir, "win-target", Some("cli"), &[]).await;
        let real_sessions = strip_windows_verbatim_path(&fs::canonicalize(&sessions_dir).unwrap().to_string_lossy());

        let mut relay = start_rust_relay(
            engine.port,
            &relay_dir,
            Some(500),
            None,
            &[("HOME", &fake_home), ("USERPROFILE", &fake_home), ("APPDATA", &fake_home), ("LOCALAPPDATA", &fake_home)],
        )
        .await;

        // See the registry row and its Windows key file.
        let proxy = wait_until(10_000, || proxy_rows(&home1).into_iter().find(|p| p.session_id == remote_sid)).await;
        assert!(proxy.messaging_socket_path.starts_with(r"\\.\pipe\"));
        let proxy_row_file = join(&[&real_sessions, &format!("{}.json", proxy.pid)]);
        let proxy_key_file = join(&[&real_sessions, &key_name(proxy.pid, &proxy.messaging_socket_path)]);
        assert!(Path::new(&proxy_row_file).exists(), "proxy row file missing: {proxy_row_file}");
        assert!(Path::new(&proxy_key_file).exists(), "proxy key file missing: {proxy_key_file}");

        // Send one `/deliver-bound` into the made-up session and verify the frame arrives.
        let msg_id = random_uuid();
        let sender_sid = random_uuid();
        let sender = json!({
            "machineId": MACHINE_B, "sessionId": sender_sid, "name": "codex-sender",
            "mode": "prompting", "agent": "codex"
        });
        let (code, res) = http_json(
            relay.port,
            "POST",
            "/deliver-bound",
            Some(&relay.token),
            None,
            Some(
                &json!({
                    "binding": {
                        "registryHome": real_sessions,
                        "runtimeSessionId": target.session_id,
                        "pid": target.pid,
                        "procStart": target.proc_start,
                        "messagingSocketPath": target.socket_path,
                        "msgId": msg_id,
                        "expiresAtMs": (js::now_ms() + 10_000) as i64
                    },
                    "sender": sender,
                    "message": { "msgId": msg_id, "text": "hello on windows", "hopChain": [] }
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(res, json!({ "outcome": "submitted" }));

        let received = wait_until(5_000, || {
            target
                .frames
                .borrow()
                .iter()
                .find(|f| f.kind == FrameKind::User && f.text("msg_id").as_deref() == Some(msg_id.as_str()))
                .cloned()
        })
        .await;
        assert!(received.content().unwrap().to_string_lossy().contains("\nhello on windows\n"));

        let reverse = wait_until(5_000, || proxy_rows(&home1).into_iter().find(|p| p.session_id == sender_sid)).await;
        let reverse_row_file = join(&[&real_sessions, &format!("{}.json", reverse.pid)]);
        let reverse_key_file = join(&[&real_sessions, &key_name(reverse.pid, &reverse.messaging_socket_path)]);
        assert!(Path::new(&reverse_row_file).exists(), "reverse row file missing: {reverse_row_file}");
        assert!(Path::new(&reverse_key_file).exists(), "reverse key file missing: {reverse_key_file}");

        // Close stdin -> exit code 0, no relay rows, and no relay key files.
        relay.close_stdin();
        let status = wait_child_exit(&mut relay.child, 10_000).await;
        assert_eq!(status.code(), Some(0));
        assert!(proxy_rows(&home1).is_empty());
        assert!(!Path::new(&proxy_row_file).exists(), "proxy row file remained after stdin EOF");
        assert!(!Path::new(&proxy_key_file).exists(), "proxy key file remained after stdin EOF");
        assert!(!Path::new(&reverse_row_file).exists(), "reverse row file remained after stdin EOF");
        assert!(!Path::new(&reverse_key_file).exists(), "reverse key file remained after stdin EOF");

        target.close().await;
        engine.stop();
    });
}

// --- Test 5: HTTP 413 limits (BRR-111), path norm (BRR-113), HTTP_PROXY (BRR-120), deleted relay dir (BRR-362), BRR-363 ---

#[cfg(unix)]
fn test_http_limits_proxy_env_partial_refresh_and_deleted_relay_dir() {
    run_local(async {
        let root = temp_dir("asb-relay-edge-");
        let r = path_str(root.path());
        let home1 = join(&[&r, "h1"]);
        let home2 = join(&[&r, "h2"]);
        let s2 = join(&[&r, "s2"]);
        for d in [join(&[&home1, "sessions"]), join(&[&home2, "sessions"]), s2.clone()] {
            make_dir(&d);
        }
        let agent2 = FakeAgent::spawn(&home2, &s2, "home2-agent", Some("cli"), &[]).await;

        let bad_peers = Rc::new(RefCell::new(false));
        let bad_peers_h = Rc::clone(&bad_peers);
        let h1_c = home1.clone();
        let h2_c = home2.clone();
        let engine = FakeHttpServer::start(Rc::new(move |_m, target, tok, _b| {
            let bp = *bad_peers_h.borrow();
            let h1_c = h1_c.clone();
            let h2_c = h2_c.clone();
            let target = target.to_owned();
            let tok = tok.to_owned();
            Box::pin(async move {
                if tok != SOURCE_TOKEN {
                    return (403, String::new());
                }
                if target == "/api/relay/homes" {
                    let homes = if bp {
                        json!([{ "path": h1_c, "remoteClaude": "auto", "hasRemoteControl": false }, { "path": h2_c, "remoteClaude": "auto", "hasRemoteControl": false }])
                    } else {
                        json!([{ "path": h1_c, "remoteClaude": "auto", "hasRemoteControl": false }])
                    };
                    return (200, json!({ "machineId": MACHINE_A, "machineName": "alpha", "homes": homes }).to_string());
                }
                if bp {
                    return (200, r#"{"peers":[{"bad":true}]}"#.into());
                }
                (200, r#"{"peers":[]}"#.into())
            })
        }))
        .await;

        let relay_dir = join(&[&r, "relay"]);
        let mut relay = start_rust_relay(engine.port, &relay_dir, Some(200), None, &[]).await;

        // BRR-113 + A6: normalized path + query string -> 200; HEAD /peers, /peers/, //peers, /deliver/ -> 404.
        assert_eq!(http_json(relay.port, "GET", "/x/../peers?a=1", Some(&relay.token), None, None).await.0, 200);
        assert_eq!(http_json(relay.port, "HEAD", "/peers", Some(&relay.token), None, None).await.0, 404);
        assert_eq!(http_json(relay.port, "GET", "/peers/", Some(&relay.token), None, None).await.0, 404);
        assert_eq!(http_json(relay.port, "GET", "//peers", Some(&relay.token), None, None).await.0, 404);
        assert_eq!(http_json(relay.port, "POST", "/deliver/", Some(&relay.token), None, Some("{}")).await.0, 404);

        // BRR-111: Content-Length 2098177 -> 413 Request Entity Too Large BEFORE token check; chunked > limit -> 413 Payload Too Large AFTER token check.
        let (sl, hdrs, body) = raw_http(
            relay.port,
            format!("POST /deliver HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 2098177\r\n\r\n", relay.port)
                .as_bytes(),
        )
        .await;
        assert_eq!(sl, "HTTP/1.1 413 Request Entity Too Large");
        assert!(hdrs.contains("Connection: close"));
        assert!(body.is_empty());

        let (sl_bad_tok, _, _) = raw_http(
            relay.port,
            format!("POST /deliver HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer wrong\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n", relay.port).as_bytes(),
        ).await;
        assert!(sl_bad_tok.starts_with("HTTP/1.1 401"));

        let big_chunk = format!(
            "POST /deliver HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nTransfer-Encoding: chunked\r\n\r\n200401\r\n",
            relay.port, relay.token
        );
        let (sl_chunk, hdrs_chunk, body_chunk) = raw_http(relay.port, big_chunk.as_bytes()).await;
        assert_eq!(sl_chunk, "HTTP/1.1 413 Payload Too Large");
        assert!(hdrs_chunk.contains("Connection: close"));
        assert!(body_chunk.is_empty());

        // BRR-363: homes reply succeeds while remote-peers has bad shape -> new home2 still appears in GET /peers!
        *bad_peers.borrow_mut() = true;
        wait_until(5_000, || {
            // Poll asynchronously via sync check not possible; sleep briefly below instead.
            Some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(450)).await;
        let (_, peers_after) = http_json(relay.port, "GET", "/peers", Some(&relay.token), None, None).await;
        assert!(peers_after["peers"].as_array().unwrap().iter().any(|p| p["sessionId"] == agent2.session_id));

        // BRR-362: delete relay dir before SIGTERM -> exits with code 1.
        fs::remove_dir_all(&relay_dir).unwrap();
        send_sig(relay.child.id(), rustix::process::Signal::TERM);
        assert_eq!(wait_child_exit(&mut relay.child, 10_000).await.code(), Some(1));

        // A1 (D-05): loopback engine calls never go through HTTP_PROXY (the proxy receives nothing, the engine gets the call).
        let proxy_hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let ph = Arc::clone(&proxy_hits);
        let eng_port = engine.port;
        let proxy_srv = FakeHttpServer::start(Rc::new(move |_m, target, _tok, _b| {
            let ph = Arc::clone(&ph);
            let target = target.to_owned();
            Box::pin(async move {
                ph.lock().unwrap().push(target);
                (200, json!({ "machineId": MACHINE_A, "machineName": "alpha", "homes": [] }).to_string())
            })
        }))
        .await;
        let proxy_url = format!("http://127.0.0.1:{}", proxy_srv.port);
        *bad_peers.borrow_mut() = false;
        let mut relay_px = start_rust_relay(
            eng_port,
            &join(&[&r, "relay-px"]),
            None,
            None,
            &[("HTTP_PROXY", &proxy_url), ("http_proxy", &proxy_url), ("NO_PROXY", "")],
        )
        .await;
        assert!(proxy_hits.lock().unwrap().is_empty(), "D-05: proxy must receive no loopback calls");
        let (code, px_peers) = http_json(relay_px.port, "GET", "/peers", Some(&relay_px.token), None, None).await;
        assert_eq!(code, 200);
        assert!(px_peers["peers"].is_array());
        send_sig(relay_px.child.id(), rustix::process::Signal::TERM);
        assert_eq!(wait_child_exit(&mut relay_px.child, 10_000).await.code(), Some(0));

        proxy_srv.stop();
        agent2.close().await;
        engine.stop();
    });
}

// --- Test 5b: Notes-1 A2, A4, A5, A7, A8, A9 regression tests ---

#[cfg(unix)]
fn test_notes_1_repairs_leak_try_join_remote_order_bound_500_refusal_rename_and_stale_key() {
    use std::os::unix::fs::PermissionsExt as _;
    run_local(async {
        let root = temp_dir("asb-relay-notes1-");
        let r = path_str(root.path());

        // A2: `add_row` failure at `write_new_file` (unwritable sessions dir) leaks zero `.sock` files.
        {
            let home = join(&[&r, "a2-home"]);
            let sessions = join(&[&home, "sessions"]);
            let rdir = join(&[&r, "a2-relay"]);
            make_dir(&sessions);
            make_dir(&rdir);
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o500)).unwrap();
            let store = RowStore::new(rdir.clone(), Platform::CURRENT, current_env(), Rc::new(Cell::new(false)));
            let peer = RemotePeer {
                machine_id: MACHINE_B.into(),
                machine_name: Units::from("beta"),
                online: true,
                session_id: random_uuid(),
                name: Units::from("task"),
                agent: RemoteAgent::Codex,
                status: Units::from("idle"),
                remote_control: false,
            };
            let noop: FrameHandler = Rc::new(|_, _| {});
            let res = store.add_row(&home, peer, &noop).await;
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(res.is_err(), "A2: write_new_file must fail on 0500 sessions dir");
            assert!(read_dir_sorted(&rdir).unwrap().is_empty(), "A2: failed add_row leaked a socket file");
        }

        // A5: `reverse_row` reads `store.remote` AFTER acquiring the queue lock (not before waiting).
        {
            let home = join(&[&r, "a5-home"]);
            let rdir = join(&[&r, "a5-relay"]);
            make_dir(&join(&[&home, "sessions"]));
            make_dir(&rdir);
            let store = Rc::new(RowStore::new(rdir, Platform::CURRENT, current_env(), Rc::new(Cell::new(false))));
            let sender_sid = random_uuid();
            store.remote.borrow_mut().push(RemotePeer {
                machine_id: MACHINE_B.into(),
                machine_name: Units::from("OldMachine"),
                online: true,
                session_id: sender_sid.clone(),
                name: Units::from("old-task"),
                agent: RemoteAgent::Codex,
                status: Units::from("idle"),
                remote_control: false,
            });
            let guard = store.queue.lock().await;
            let st2 = Rc::clone(&store);
            let h2 = home.clone();
            let sid2 = sender_sid.clone();
            let rev_task = spawn_local(async move {
                let sender = DeliverSender {
                    machine_id: MACHINE_B.into(),
                    session_id: sid2,
                    name: Units::from("sender"),
                    mode: "prompting".into(),
                    agent: RemoteAgent::Codex,
                };
                let noop: FrameHandler = Rc::new(|_, _| {});
                st2.reverse_row(&h2, &sender, &noop).await
            });
            tokio::task::yield_now().await;
            store.remote.replace(vec![RemotePeer {
                machine_id: MACHINE_B.into(),
                machine_name: Units::from("UpdatedMachine"),
                online: true,
                session_id: sender_sid,
                name: Units::from("new-task"),
                agent: RemoteAgent::Codex,
                status: Units::from("working"),
                remote_control: false,
            }]);
            drop(guard);
            let row = rev_task.await.unwrap().unwrap();
            assert_eq!(row.borrow().peer.machine_name.to_string_lossy(), "UpdatedMachine");
            assert_eq!(row.borrow().name, "updatedmachine-new-task");
            let pid = row.borrow().pid;
            assert_eq!((live_peers(&home).len(), pid_gone(pid)), (1, false));
            store.remove_all_rows().await;
            wait_until(5_000, || pid_gone(pid).then_some(())).await;
            // Another program ends the placeholder of a row: a zombie would keep its PID and start time, and the row would stay live.
            let peer = row.borrow().peer.clone();
            let noop: FrameHandler = Rc::new(|_, _| {});
            let pid = store.add_row(&home, peer, &noop).await.unwrap().borrow().pid;
            send_sig(pid, rustix::process::Signal::KILL);
            wait_until(5_000, || pid_gone(pid).then_some(())).await;
            assert!(live_peers(&home).is_empty());
            // Its name is free again.
            let other = RemotePeer { session_id: random_uuid(), ..row.borrow().peer.clone() };
            assert_eq!(store.add_row(&home, other, &noop).await.unwrap().borrow().name, "updatedmachine-new-task");
            store.remove_all_rows().await;
            // A placeholder that reads no input gets its signal before the relay ends: no task has to run for it.
            let bin = join(&[&r, "bin"]);
            make_dir(&bin);
            let deaf = join(&[&bin, "cat"]);
            fs::write(&deaf, "#!/bin/sh\nwhile :; do sleep 0.05; done\n").unwrap();
            fs::set_permissions(&deaf, fs::Permissions::from_mode(0o700)).unwrap();
            let env = Env::from([("PATH".to_owned(), format!("{bin}:/usr/bin:/bin"))]);
            let store = RowStore::new(store.relay_dir.clone(), Platform::CURRENT, env, Rc::new(Cell::new(false)));
            let peer = row.borrow().peer.clone();
            let pid = store.add_row(&home, peer, &noop).await.unwrap().borrow().pid;
            store.remove_all_rows().await;
            let is_running =
                || fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| !stat.contains(") Z "));
            for _ in 0..200 {
                if is_running() {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            assert!(!is_running());
        }

        // The stop: the removal of all rows has the next place in the queue at once, and a message that comes after it gets none.
        for is_busy in [false, true] {
            let home = join(&[&r, &format!("stop-{is_busy}")]);
            let rdir = join(&[&home, "relay"]);
            make_dir(&join(&[&home, "sessions"]));
            make_dir(&rdir);
            let store = Rc::new(RowStore::new(rdir, Platform::CURRENT, current_env(), Rc::new(Cell::new(false))));
            let noop: FrameHandler = Rc::new(|_, _| {});
            let sender = |name: &str| DeliverSender {
                machine_id: MACHINE_B.into(),
                session_id: random_uuid(),
                name: Units::from(name),
                mode: "prompting".into(),
                agent: RemoteAgent::Codex,
            };
            store.reverse_row(&home, &sender("first"), &noop).await.unwrap();
            let turn = if is_busy { Some(store.queue.lock().await) } else { None };
            let removal = store.begin_last_removal();
            let (late, home_of_late, late_sender) = (Rc::clone(&store), home.clone(), sender("late"));
            let message = spawn_local(async move {
                let noop: FrameHandler = Rc::new(|_, _| {});
                late.reverse_row(&home_of_late, &late_sender, &noop).await.map(|_| ())
            });
            // The message waits before the removal goes on.
            tokio::task::yield_now().await;
            drop(turn);
            removal.await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!message.is_finished(), "is_busy: {is_busy}");
            assert!(store.rows.borrow().is_empty() && live_peers(&home).is_empty());
            message.abort();
        }

        // A9: `remove_stale_rows` leaves the `.key` file intact when deleting `<pid>.json` fails.
        {
            let home = join(&[&r, "a9-home"]);
            let sessions = join(&[&home, "sessions"]);
            make_dir(&sessions);
            let dead_pid = 999_999u32;
            let sock = "/tmp/dead.sock";
            let row_file = join(&[&sessions, &format!("{dead_pid}.json")]);
            let key_file = join(&[&sessions, &key_name(dead_pid, sock)]);
            fs::write(
                &row_file,
                json!({ "pid": dead_pid, "entrypoint": "asb-relay", "procStart": "1", "messagingSocketPath": sock })
                    .to_string(),
            )
            .unwrap();
            fs::set_permissions(&row_file, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(&key_file, json!({ "pid": dead_pid, "procStart": "1", "token": "a" }).to_string()).unwrap();
            fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600)).unwrap();
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o500)).unwrap();
            remove_stale_rows(&home, Platform::CURRENT).await;
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(Path::new(&row_file).exists(), "A9: row file should still exist on 0500 dir");
            assert!(Path::new(&key_file).exists(), "A9: key file must stay when row unlink fails");
        }

        // A4: `tick` uses `try_join!` so one immediate 500 + one hanging route fails at once and retries quickly.
        {
            let homes_hits = Rc::new(Cell::new(0usize));
            let hh = Rc::clone(&homes_hits);
            let hang_engine = FakeHttpServer::start(Rc::new(move |_m, target, tok, _b| {
                let hh = Rc::clone(&hh);
                let target = target.to_owned();
                let tok = tok.to_owned();
                Box::pin(async move {
                    if tok != SOURCE_TOKEN {
                        return (403, String::new());
                    }
                    if target == "/api/relay/homes" {
                        let n = hh.get() + 1;
                        hh.set(n);
                        if n == 1 {
                            return (
                                200,
                                json!({ "machineId": MACHINE_A, "machineName": "alpha", "homes": [] }).to_string(),
                            );
                        }
                        return (500, "{}".into());
                    }
                    // Hang `/api/relay/remote-peers` well past `refresh_ms`.
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    (200, r#"{"peers":[]}"#.into())
                })
            }))
            .await;
            let mut rel = start_rust_relay(hang_engine.port, &join(&[&r, "a4-relay"]), Some(120), None, &[]).await;
            // With `try_join!`, >= 4 `/api/relay/homes` calls happen within 2 s (not blocked 30 s by hanging peers).
            wait_until(2_500, || (homes_hits.get() >= 4).then_some(())).await;
            send_sig(rel.child.id(), rustix::process::Signal::TERM);
            assert_eq!(wait_child_exit(&mut rel.child, 10_000).await.code(), Some(0));
            hang_engine.stop();
        }

        // A7 (`bound_peer` error -> HTTP 500) + A8 (refusal machineName read AFTER delayed engine reply).
        {
            let home = join(&[&r, "a78-home"]);
            let sessions = join(&[&home, "sessions"]);
            let sdir = join(&[&r, "a78-s"]);
            make_dir(&sessions);
            make_dir(&sdir);
            let agent = FakeAgent::spawn(&home, &sdir, "cl-a78", Some("cli"), &[]).await;
            let remote_sid = random_uuid();
            let machine_name = Rc::new(RefCell::new("beta".to_owned()));
            let mn_h = Rc::clone(&machine_name);
            let home_c = home.clone();
            let rsid_c = remote_sid.clone();
            let eng = FakeHttpServer::start(Rc::new(move |_m, target, tok, _b| {
                let mn_h = Rc::clone(&mn_h);
                let home_c = home_c.clone();
                let rsid_c = rsid_c.clone();
                let target = target.to_owned();
                let tok = tok.to_owned();
                Box::pin(async move {
                    if tok != SOURCE_TOKEN {
                        return (403, String::new());
                    }
                    if target == "/api/relay/homes" {
                        return (
                            200,
                            json!({ "machineId": MACHINE_A, "machineName": "alpha", "homes": [{ "path": home_c, "remoteClaude": "auto", "hasRemoteControl": false }] }).to_string(),
                        );
                    }
                    if target == "/api/relay/remote-peers" {
                        let cur = mn_h.borrow().clone();
                        return (
                            200,
                            json!({ "peers": [{ "machineId": MACHINE_B, "machineName": cur, "online": true, "sessionId": rsid_c, "name": "task", "agent": "codex", "status": "idle", "remoteControl": false }] }).to_string(),
                        );
                    }
                    // A8: delay `/api/relay/send` while a tick renames machineName to `beta-renamed`.
                    *mn_h.borrow_mut() = "beta-renamed".to_owned();
                    tokio::time::sleep(Duration::from_millis(450)).await;
                    (200, r#"{"ok":false,"reason":"machine-offline"}"#.into())
                })
            }))
            .await;

            let mut rel = start_rust_relay(eng.port, &join(&[&r, "a78-relay"]), Some(120), Some("linux"), &[]).await;
            let proxy = wait_until(5_000, || proxy_rows(&home).into_iter().find(|p| p.session_id == remote_sid)).await;

            // A8: send a frame to proxy; refusal must carry the updated machineName `beta-renamed`.
            let msg_id = random_uuid();
            let s = Sender {
                address: &agent.address,
                name: "cl-a78",
                session_id: &agent.session_id,
                mode: "prompting",
                token: None,
            };
            let f = user_frame(&proxy.session_id, &s, &msg_id, &Units::from("ping"), &[]);
            assert!(send_frames(&home, &proxy, &[f], SendOptions::default()).await.unwrap());
            let refusal = wait_until(5_000, || {
                agent
                    .frames
                    .borrow()
                    .iter()
                    .find(|fr| fr.text("orig_msg_id").as_deref() == Some(msg_id.as_str()))
                    .cloned()
            })
            .await;
            assert_eq!(refusal.text("reason").as_deref(), Some("beta-renamed is not reachable."));

            // A7: unreadable `sessions` dir makes `bound_peer` fail -> HTTP 500 (not 200 not-sent/target-changed).
            let real_sessions = path_str(&fs::canonicalize(&sessions).unwrap());
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o000)).unwrap();
            let mid2 = random_uuid();
            let (code, _) = http_json(
                rel.port,
                "POST",
                "/deliver-bound",
                Some(&rel.token),
                None,
                Some(
                    &json!({
                        "binding": {
                            "registryHome": real_sessions, "runtimeSessionId": agent.session_id,
                            "pid": agent.pid, "procStart": agent.proc_start,
                            "messagingSocketPath": agent.socket_path, "msgId": mid2,
                            "expiresAtMs": (js::now_ms() + 10_000) as i64
                        },
                        "sender": { "machineId": MACHINE_B, "sessionId": random_uuid(), "name": "codex", "mode": "prompting", "agent": "codex" },
                        "message": { "msgId": mid2, "text": "x", "hopChain": [] }
                    })
                    .to_string(),
                ),
            )
            .await;
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(code, 500, "A7: bound_peer error must return HTTP 500");

            send_sig(rel.child.id(), rustix::process::Signal::TERM);
            assert_eq!(wait_child_exit(&mut rel.child, 10_000).await.code(), Some(0));
            agent.close().await;
            eng.stop();
        }
    });
}

// --- Test 6: Real stream-json pipe child (direct + through relay /deliver-bound phoneInput) ---

#[cfg(target_os = "linux")]
fn test_deliver_claude_native_real_stream_json_pipe_and_relay_phone_input() {
    run_local(async {
        let exe = path_str(own_program().expect("own_program"));

        // Direct native delivery into our own stream-json pipe child.
        let mut child = Command::new(&exe)
            .args(["--stream-json-echo", "--input-format", "stream-json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let outcome =
            deliver_claude_native(child.id(), None, Units::from("hello via pipe"), Rc::new(|| Ok(true))).await.unwrap();
        assert_eq!(outcome, ClaudeNativeOutcome::Sent);
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(out, claude_input_line(&Units::from("hello via pipe")));

        // End-to-end through the real relay's `/deliver-bound` with `phoneInput`.
        let root = temp_dir("asb-relay-native-pipe-");
        let r = path_str(root.path());
        let home1 = join(&[&r, "claude"]);
        let s1 = join(&[&r, "s"]);
        make_dir(&join(&[&home1, "sessions"]));
        make_dir(&s1);

        let h1_c = home1.clone();
        let engine = FakeHttpServer::start(Rc::new(move |_m, target, tok, _b| {
            let h1_c = h1_c.clone();
            let target = target.to_owned();
            let tok = tok.to_owned();
            Box::pin(async move {
                if tok != SOURCE_TOKEN {
                    return (403, String::new());
                }
                if target == "/api/relay/homes" {
                    return (
                        200,
                        json!({ "machineId": MACHINE_A, "machineName": "alpha", "homes": [{ "path": h1_c, "remoteClaude": "auto", "hasRemoteControl": false }] }).to_string(),
                    );
                }
                (200, r#"{"peers":[]}"#.into())
            })
        }))
        .await;

        let mut pipe_child = Command::new(&exe)
            .args(["--stream-json-echo", "--input-format", "stream-json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = pipe_child.id();
        let sid = random_uuid();
        let frames: Rc<RefCell<Vec<Frame>>> = Rc::new(RefCell::new(Vec::new()));
        let fc = Rc::clone(&frames);
        let box_sock = inbox(
            &s1,
            move |f| {
                fc.borrow_mut().push(f);
                Ok(())
            },
            Some(&format!("{pid}.sock")),
            None,
        )
        .unwrap();
        let sock_path = socket_path(&box_sock.address).unwrap();
        let pstart = process_start(pid).await.unwrap();
        let row_path = join(&[&home1, "sessions", &format!("{pid}.json")]);
        fs::write(
            &row_path,
            json!({
                "pid": pid, "sessionId": sid, "cwd": "/tmp", "name": "cl-native",
                "procStart": pstart, "messagingSocketPath": sock_path,
                "peerProtocol": 1, "peerFeatures": [], "status": "idle", "entrypoint": "claude-desktop"
            })
            .to_string(),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&row_path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let mut relay = start_rust_relay(engine.port, &join(&[&r, "relay"]), None, Some("linux"), &[]).await;
        let h1_real = path_str(&fs::canonicalize(join(&[&home1, "sessions"])).unwrap());
        let msg_id = random_uuid();
        let (_, res) = http_json(
            relay.port,
            "POST",
            "/deliver-bound",
            Some(&relay.token),
            None,
            Some(
                &json!({
                    "binding": {
                        "registryHome": h1_real, "runtimeSessionId": sid, "pid": pid,
                        "procStart": pstart, "messagingSocketPath": sock_path,
                        "msgId": msg_id, "expiresAtMs": (js::now_ms() + 10_000) as i64
                    },
                    "sender": { "machineId": MACHINE_A, "sessionId": random_uuid(), "name": "user", "mode": "unknown", "agent": "phone" },
                    "message": { "msgId": msg_id, "text": "fallback text", "hopChain": [] },
                    "phoneInput": "native claude text"
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(res, json!({ "outcome": "submitted" }));

        let mut received = String::new();
        pipe_child.stdout.take().unwrap().read_to_string(&mut received).unwrap();
        assert_eq!(received, claude_input_line(&Units::from("native claude text")));
        assert!(frames.borrow().is_empty());

        relay.kill_and_wait();
        let _ = pipe_child.kill();
        let _ = pipe_child.wait();
        let _ = box_sock.close().await;
        engine.stop();
    });
}

// --- Test 7: Real stream-json socketpair child (only inspects our own parent + child PIDs in /proc) ---

#[cfg(target_os = "linux")]
fn test_deliver_claude_native_real_stream_json_socketpair() {
    run_local(async {
        let exe = path_str(own_program().expect("own_program"));
        let (parent_sock, child_sock) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut child = Command::new(&exe)
            .args(["--stream-json-echo", "--input-format", "stream-json"])
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(child_sock)))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let child_pid = child.id();
        let link = fs::read_link(format!("/proc/{child_pid}/fd/0")).unwrap();
        assert!(link.to_string_lossy().starts_with("socket:["));

        // Skip cleanly if pidfd_getfd is denied on this host (same gate as bridge/test/claude-input.test.ts).
        if asb_bridge::claude_input::pidfd_get_fd(child_pid, 0).is_none() {
            drop(parent_sock);
            let _ = child.kill();
            let _ = child.wait();
            return;
        }

        // Inject /proc listing with ONLY our own parent and child PIDs (never scans any other process).
        let own_pids = vec![std::process::id().to_string(), child_pid.to_string()];
        let mut deps = ClaudeInputDeps::default_system();
        let real_readdir = Rc::clone(&deps.readdir);
        deps.readdir = Rc::new(move |path| {
            let own = own_pids.clone();
            let rr = Rc::clone(&real_readdir);
            Box::pin(async move { if path == "/proc" { Ok(own) } else { rr(path).await } })
        });

        let outcome = deliver_claude_native_with_deps(
            child_pid,
            None,
            Units::from("hello via socket"),
            Rc::new(|| Ok(true)),
            &deps,
        )
        .await
        .unwrap();
        assert_eq!(outcome, ClaudeNativeOutcome::Sent);
        drop(parent_sock);
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(out, claude_input_line(&Units::from("hello via socket")));
    });
}

// --- Test 8: Fake kitty script, own -L asb-test-<rand> tmux server, and own Python pty master ---

#[cfg(target_os = "linux")]
fn test_deliver_claude_native_real_kitty_tmux_and_pty() {
    run_local(async {
        let exe = path_str(own_program().expect("own_program"));

        // 1) Fake kitty script on isolated PATH (never touches any real kitty).
        {
            let root = temp_dir("asb-native-kitty-");
            let r = path_str(root.path());
            let bin_dir = join(&[&r, "bin"]);
            make_dir(&bin_dir);
            let log_path = join(&[&r, "kitty.log"]);
            let fake_kitty = join(&[&bin_dir, "kitty"]);
            let script = format!(
                "#!/bin/sh\nprintf 'ARGS:' >> \"{log_path}\"\nfor a in \"$@\"; do printf '[%s]' \"$a\" >> \"{log_path}\"; done\nprintf '\\nSTDIN:' >> \"{log_path}\"\ncase \"$*\" in *--stdin*) cat >> \"{log_path}\" ;; esac\nprintf '\\n---\\n' >> \"{log_path}\"\n"
            );
            fs::write(&fake_kitty, script).unwrap();
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&fake_kitty, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let sock_listen = format!("unix:{}/kitty.sock", r);
            // Spawn our own Python child attached to a fresh pty with KITTY_LISTEN_ON + KITTY_WINDOW_ID.
            let helper = r#"
import os, pty, subprocess, sys, time
master, slave = pty.openpty()
env = {"PATH": os.environ.get("PATH", ""), "KITTY_LISTEN_ON": sys.argv[1], "KITTY_WINDOW_ID": "7"}
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"], stdin=slave, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
os.close(slave)
print(child.pid, flush=True)
sys.stdin.read()
child.kill()
child.wait()
os.close(master)
"#;
            let mut pty_parent = Command::new("python3")
                .args(["-c", helper, &sock_listen])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut line = String::new();
            io::BufReader::new(pty_parent.stdout.take().unwrap()).read_line(&mut line).unwrap();
            let child_pid: u32 = line.trim().parse().unwrap();

            let out = Command::new(&exe)
                .args(["--run-native-deliver", &child_pid.to_string(), "/exit\tok"])
                .env_clear()
                .env("PATH", format!("{bin_dir}:/usr/bin:/bin"))
                .output()
                .unwrap();
            let _ = pty_parent.kill();
            let _ = pty_parent.wait();
            assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "sent");
            let logged = fs::read_to_string(&log_path).unwrap();
            assert!(
                logged.contains(&format!(
                    "ARGS:[@][--to][{sock_listen}][send-text][--match][id:7][--bracketed-paste=auto][--stdin]\nSTDIN:/exit    ok\n"
                )),
                "unexpected kitty log: {logged}"
            );
            assert!(
                logged.contains(&format!("ARGS:[@][--to][{sock_listen}][send-key][--match][id:7][enter]\nSTDIN:\n")),
                "unexpected kitty log: {logged}"
            );
        }

        // 2) Own tmux server with `-L asb-test-<rand>` and isolated `TMUX_TMPDIR` (never touches user tmux).
        if Command::new("tmux")
            .arg("-V")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            let root = temp_dir("asb-native-tmux-");
            let r = path_str(root.path());
            let tmux_tmp = join(&[&r, "tmux"]);
            make_dir(&tmux_tmp);
            let sock_name = format!("asb-test-{}", random_hex(6));
            struct TmuxCleanup(String, String);
            impl Drop for TmuxCleanup {
                fn drop(&mut self) {
                    let _ = Command::new("tmux")
                        .args(["-L", &self.0, "kill-server"])
                        .env("TMUX_TMPDIR", &self.1)
                        .env_remove("TMUX")
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
            let _guard = TmuxCleanup(sock_name.clone(), tmux_tmp.clone());

            let ready_file = join(&[&r, "ready.txt"]);
            let out_file = join(&[&r, "out.hex"]);
            let pane_py = format!(
                "import os, sys, tty; tty.setraw(0); open({ready:?}, 'w').write(f'{{os.getpid()}}\\n{{os.environ[\"TMUX\"]}}\\n{{os.environ[\"TMUX_PANE\"]}}\\n'); data = b''; \nwhile b'\\r' not in data: data += os.read(0, 4096)\nopen({out:?}, 'w').write(data.hex())",
                ready = ready_file,
                out = out_file,
            );
            let status = Command::new("tmux")
                .args(["-L", &sock_name, "-f", "/dev/null", "new-session", "-d", "-s", "s1", "python3", "-c", &pane_py])
                .env("TMUX_TMPDIR", &tmux_tmp)
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .status()
                .unwrap();
            assert!(status.success());

            let info =
                wait_until(5_000, || fs::read_to_string(&ready_file).ok().filter(|s| s.lines().count() >= 3)).await;
            let lines: Vec<&str> = info.lines().collect();
            let pane_pid: u32 = lines[0].parse().unwrap();
            let tmux_env = lines[1];

            let out = Command::new(&exe)
                .args(["--run-native-deliver", &pane_pid.to_string(), "hello via tmux"])
                .env("TMUX", tmux_env)
                .env("TMUX_TMPDIR", &tmux_tmp)
                .env_remove("KITTY_LISTEN_ON")
                .env_remove("KITTY_WINDOW_ID")
                .output()
                .unwrap();
            assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "sent");

            let hex_out = wait_until(5_000, || fs::read_to_string(&out_file).ok().filter(|s| !s.is_empty())).await;
            let raw_bytes: Vec<u8> =
                (0..hex_out.len()).step_by(2).map(|i| u8::from_str_radix(&hex_out[i..i + 2], 16).unwrap()).collect();
            let received = String::from_utf8_lossy(&raw_bytes);
            assert!(received.contains("hello via tmux") && received.ends_with('\r'), "got: {received:?}");
        }

        // 3) Own Python pty master (gated on ptrace_scope == 0; injects ONLY parent + child PIDs into /proc).
        let ptrace_scope = fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        if ptrace_scope == 0 {
            let child_py = concat!(
                "import os, sys, tty\n",
                "tty.setraw(0)\n",
                "sys.stdout.write('ready\\n'); sys.stdout.flush()\n",
                "data = b''\n",
                "while not data.endswith(b'\\x1b[201~\\r'): data += os.read(0, 65536)\n",
                "sys.stdout.write(data.hex()); sys.stdout.flush()\n",
            );
            let helper_py = format!(
                concat!(
                    "import fcntl, os, pty, subprocess, sys, termios\n",
                    "master, slave = pty.openpty()\n",
                    "os.set_blocking(master, False)\n",
                    "def take_terminal():\n",
                    "    os.setsid()\n",
                    "    fcntl.ioctl(0, termios.TIOCSCTTY, 0)\n",
                    "child = subprocess.Popen([sys.executable, '-c', {child_py:?}], stdin=slave, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, preexec_fn=take_terminal, env={{'PATH': os.environ.get('PATH', '')}})\n",
                    "os.close(slave)\n",
                    "child.stdout.readline()\n",
                    "print(child.pid, flush=True)\n",
                    "sys.stdout.write(child.stdout.read().decode('ascii')); sys.stdout.flush()\n",
                ),
                child_py = child_py
            );
            let mut parent = Command::new("python3")
                .args(["-c", &helper_py])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let parent_pid = parent.id();
            let mut reader = io::BufReader::new(parent.stdout.take().unwrap());
            let mut first_line = String::new();
            reader.read_line(&mut first_line).unwrap();
            let child_pid: u32 = first_line.trim().parse().unwrap();

            let own_pids = vec![parent_pid.to_string(), child_pid.to_string()];
            let mut deps = ClaudeInputDeps::default_system();
            let real_readdir = Rc::clone(&deps.readdir);
            deps.readdir = Rc::new(move |path| {
                let own = own_pids.clone();
                let rr = Rc::clone(&real_readdir);
                Box::pin(async move { if path == "/proc" { Ok(own) } else { rr(path).await } })
            });

            let text = format!("hello via pty\n{}", "w".repeat(5000));
            let outcome = deliver_claude_native_with_deps(
                child_pid,
                None,
                Units::from(text.as_str()),
                Rc::new(|| Ok(true)),
                &deps,
            )
            .await
            .unwrap();
            assert_eq!(outcome, ClaudeNativeOutcome::Sent);

            let mut hex = String::new();
            reader.read_to_string(&mut hex).unwrap();
            let _ = parent.kill();
            let _ = parent.wait();
            let bytes: Vec<u8> =
                (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
            assert_eq!(String::from_utf8(bytes).unwrap(), format!("\x1b[200~{}\x1b[201~\r", text.replace('\n', "\r")));
        }
    });
}

// --- Ignored Test 9: 210-sequence real-process Bun 1.26.0 vs Rust relay comparison (ASB_BASELINE required) ---

#[cfg(unix)]
struct Rng(u64);

#[cfg(unix)]
impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn usize(&mut self, max: usize) -> usize {
        (self.next_u64() as usize) % max
    }

    fn bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn uuid(&mut self) -> String {
        let a = self.next_u64();
        let b = self.next_u64();
        let bytes: [u8; 16] = [
            (a >> 56) as u8,
            (a >> 48) as u8,
            (a >> 40) as u8,
            (a >> 32) as u8,
            (a >> 24) as u8,
            (a >> 16) as u8,
            (((a >> 8) as u8) & 0x0f) | 0x40,
            a as u8,
            (((b >> 56) as u8) & 0x3f) | 0x80,
            (b >> 48) as u8,
            (b >> 40) as u8,
            (b >> 32) as u8,
            (b >> 24) as u8,
            (b >> 16) as u8,
            (b >> 8) as u8,
            b as u8,
        ];
        format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3],
            bytes[4],
            bytes[5],
            bytes[6],
            bytes[7],
            bytes[8],
            bytes[9],
            bytes[10],
            bytes[11],
            bytes[12],
            bytes[13],
            bytes[14],
            bytes[15],
        )
    }

    fn hop(&mut self) -> String {
        format!("{:016x}{:08x}", self.next_u64(), self.next_u64() as u32)
    }
}

#[cfg(unix)]
fn baseline_root() -> String {
    let base = std::env::var("ASB_BASELINE").expect("ASB_BASELINE must be set for ignored baseline tests");
    assert!(!base.is_empty(), "ASB_BASELINE must not be empty");
    assert!(
        Path::new(&join(&[&base, "bridge", "src", "relay.ts"])).is_file(),
        "ASB_BASELINE missing bridge/src/relay.ts: {base}"
    );
    base
}

#[cfg(unix)]
fn find_bun_bin() -> String {
    asb_core::platform_paths::find_bun(Platform::CURRENT, &current_env(), asb_core::platform_paths::executable_file)
        .expect("find_bun failed")
        .expect("bun not found on PATH or standard folders")
}

#[cfg(unix)]
struct CapturedRelay {
    port: u16,
    token: String,
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
}

#[cfg(unix)]
impl CapturedRelay {
    async fn spawn(
        program: &str,
        args: &[String],
        engine_port: u16,
        relay_dir: &str,
        extra_env: &[(&str, &str)],
    ) -> Self {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .env("ASB_ENGINE_URL", format!("http://127.0.0.1:{engine_port}"))
            .env("ASB_SOURCE_TOKEN", SOURCE_TOKEN)
            .env("ASB_RELAY_DIR", relay_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn relay");
        let stdin = child.stdin.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let stderr_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sl = Arc::clone(&stderr_lines);
        std::thread::spawn(move || {
            let reader = io::BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                sl.lock().unwrap().push(line);
            }
        });
        let mut out = io::BufReader::new(child.stdout.take().unwrap());
        let (n, line, mut out) = tokio::task::spawn_blocking(move || {
            let mut line = String::new();
            let n = out.read_line(&mut line).unwrap();
            (n, line, out)
        })
        .await
        .unwrap();
        assert!(n > 0, "relay ({program}) ended before first stdout line; stderr={:?}", stderr_lines.lock().unwrap());
        let parsed: Value = serde_json::from_str(line.trim()).expect("valid first line json");
        let port = parsed["port"].as_u64().unwrap() as u16;
        let token = parsed["token"].as_str().unwrap().to_owned();
        std::thread::spawn(move || {
            let mut sink = [0u8; 256];
            while matches!(out.read(&mut sink), Ok(k) if k > 0) {}
        });
        Self { port, token, child, stdin: Some(stdin), stderr_lines }
    }

    fn take_stderr(&self) -> Vec<String> {
        std::mem::take(&mut *self.stderr_lines.lock().unwrap())
    }
}

#[cfg(unix)]
async fn http_full(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    host: Option<&str>,
    body: Option<&str>,
) -> (String, String, Vec<u8>) {
    let host_val = host.map(str::to_owned).unwrap_or_else(|| format!("127.0.0.1:{port}"));
    let auth_hdr = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let body_bytes = body.unwrap_or("");
    let cl_hdr = if body.is_some() { format!("Content-Length: {}\r\n", body_bytes.len()) } else { String::new() };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_val}\r\n{auth_hdr}{cl_hdr}Connection: close\r\n\r\n{body_bytes}"
    );
    let (status_line, hdrs, raw_body) = raw_http(port, req.as_bytes()).await;
    let ct = hdrs
        .split("\r\n")
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-type").then(|| v.trim().to_owned())
        })
        .unwrap_or_default();
    (status_line, ct, raw_body)
}

#[cfg(unix)]
struct CompareEngineState {
    homes: Value,
    peers: Value,
    send_reply: (u16, String),
    receipt_reply: (u16, String),
    fail_peers: bool,
    calls: Vec<(String, String, String)>,
    ticks: usize,
}

#[cfg(unix)]
struct CompareSide {
    _root: TempDir,
    root_path: String,
    home1: String,
    home2: String,
    sock_dir: String,
    relay_dir: String,
    engine_state: Rc<RefCell<CompareEngineState>>,
    engine: FakeHttpServer,
    a1: FakeAgent,
    a2: FakeAgent,
    a3: FakeAgent,
    outbox_srv: asb_bridge::outbound::OutboundServer,
    relay: CapturedRelay,
}

#[cfg(unix)]
impl CompareSide {
    async fn start(
        is_bun: bool,
        bun_bin: &str,
        relay_ts: &str,
        sid1: &str,
        sid2: &str,
        sid3: &str,
        refresh_ms: u64,
    ) -> Self {
        let root = temp_dir(if is_bun { "asb-cmp-bun-" } else { "asb-cmp-rust-" });
        let r = path_str(root.path());
        let home1 = join(&[&r, "h1"]);
        let home2 = join(&[&r, "h2"]);
        let sock_dir = join(&[&r, "s"]);
        let relay_dir = join(&[&r, "relay"]);
        for d in [join(&[&home1, "sessions"]), join(&[&home2, "sessions"]), sock_dir.clone()] {
            make_dir(&d);
        }

        let spawn_fixed = |home: String,
                           sdir: String,
                           name: &'static str,
                           ep: Option<&'static str>,
                           feats: &'static [&'static str],
                           sid: String| async move {
            let mut agent = FakeAgent::spawn(&home, &sdir, name, ep, feats).await;
            let row_path = join(&[&home, "sessions", &format!("{}.json", agent.pid)]);
            let mut val: Value = serde_json::from_str(&fs::read_to_string(&row_path).unwrap()).unwrap();
            val["sessionId"] = json!(sid);
            fs::write(&row_path, val.to_string()).unwrap();
            agent.session_id = sid;
            agent
        };
        let a1 = spawn_fixed(home1.clone(), sock_dir.clone(), "cl-one", Some("cli"), &[], sid1.to_owned()).await;
        let a2 = spawn_fixed(
            home2.clone(),
            sock_dir.clone(),
            "cx-two",
            Some("codex-asb-bridge"),
            &["phone-input"],
            sid2.to_owned(),
        )
        .await;
        let a3 = spawn_fixed(
            home1.clone(),
            sock_dir.clone(),
            "ag-three",
            Some("agy-asb-bridge"),
            &["phone-input"],
            sid3.to_owned(),
        )
        .await;

        struct FixedOutbox;
        impl OutboundHandlers for FixedOutbox {
            fn can_write(&self, _: &[Frame]) -> io::Result<bool> {
                Ok(true)
            }
            fn on_request(&self) -> io::Result<()> {
                Ok(())
            }
            fn on_receipt(&self, _: &ExactReceipt) -> io::Result<usize> {
                Ok(1)
            }
        }
        let outbox_srv =
            outbound_server(&join(&[&sock_dir, "ob.out"]), &home1, "uds:/dev/null", None, Rc::new(FixedOutbox))
                .unwrap();

        let init_homes = json!([
            { "path": home1, "remoteClaude": "auto", "hasRemoteControl": false },
            { "path": home2, "remoteClaude": "bridge", "hasRemoteControl": false }
        ]);
        let engine_state = Rc::new(RefCell::new(CompareEngineState {
            homes: init_homes,
            peers: json!([]),
            send_reply: (200, r#"{"ok":true,"outcome":"socket-written"}"#.into()),
            receipt_reply: (200, r#"{"sent":true}"#.into()),
            fail_peers: false,
            calls: Vec::new(),
            ticks: 0,
        }));
        let st_h = Rc::clone(&engine_state);
        let engine = FakeHttpServer::start(Rc::new(move |method, target, tok, body| {
            let st_h = Rc::clone(&st_h);
            let method = method.to_owned();
            let target = target.to_owned();
            let tok = tok.to_owned();
            Box::pin(async move {
                if tok != SOURCE_TOKEN {
                    return (403, String::new());
                }
                if target == "/api/relay/homes" {
                    let h = st_h.borrow().homes.clone();
                    return (200, json!({ "machineId": MACHINE_A, "machineName": "alpha", "homes": h }).to_string());
                }
                if target == "/api/relay/remote-peers" {
                    let mut st = st_h.borrow_mut();
                    st.ticks += 1;
                    if st.fail_peers {
                        return (200, r#"{"peers":[{"invalid":true}]}"#.into());
                    }
                    return (200, json!({ "peers": st.peers }).to_string());
                }
                let body_str = String::from_utf8_lossy(&body).into_owned();
                let mut st = st_h.borrow_mut();
                st.calls.push((method, target.clone(), body_str));
                if target == "/api/relay/receipt" { st.receipt_reply.clone() } else { st.send_reply.clone() }
            })
        }))
        .await;

        let relay = if is_bun {
            let script = format!(
                "import {{ main }} from {}; await main({refresh_ms}, 'linux');",
                serde_json::to_string(relay_ts).unwrap()
            );
            CapturedRelay::spawn(bun_bin, &["-e".into(), script], engine.port, &relay_dir, &[]).await
        } else {
            let exe = path_str(own_program().expect("own_program"));
            CapturedRelay::spawn(
                &exe,
                &[
                    "--run-relay".into(),
                    "--refresh-ms".into(),
                    refresh_ms.to_string(),
                    "--platform".into(),
                    "linux".into(),
                ],
                engine.port,
                &relay_dir,
                &[],
            )
            .await
        };

        Self {
            _root: root,
            root_path: r,
            home1,
            home2,
            sock_dir,
            relay_dir,
            engine_state,
            engine,
            a1,
            a2,
            a3,
            outbox_srv,
            relay,
        }
    }

    fn row_snapshot(&self, home: &str) -> Vec<Value> {
        let mut rows: Vec<Value> = proxy_rows(home)
            .into_iter()
            .map(|p| {
                json!({
                    "sessionId": p.session_id,
                    "name": p.name.to_string_lossy(),
                    "status": p.status.to_string_lossy(),
                    "entrypoint": p.entrypoint,
                    "cwd": p.cwd.to_string_lossy(),
                    "peerFeatures": p.peer_features,
                })
            })
            .collect();
        rows.sort_by_key(ToString::to_string);
        rows
    }

    fn key_files(&self, home: &str) -> Vec<String> {
        read_dir_sorted(join(&[home, "sessions"]))
            .unwrap_or_default()
            .into_iter()
            .filter(|n| n.ends_with(".key"))
            .collect()
    }

    fn normalize_frames(&self, frames: &[Frame]) -> Vec<Value> {
        frames
            .iter()
            .map(|f| {
                let mut v = f.value().to_value();
                if let Some(obj) = v.as_object_mut() {
                    if obj.get("type").and_then(Value::as_str) == Some("control") {
                        obj.insert("msg_id".into(), json!("<CTRL_ID>"));
                    }
                    if let Some(from) = obj.get("from").and_then(Value::as_str) {
                        let norm =
                            if from.contains(&self.root_path) { "uds:<SOCK>".to_owned() } else { from.to_owned() };
                        obj.insert("from".into(), json!(norm));
                    }
                    if let Some(msg) = obj.get_mut("message").and_then(Value::as_object_mut)
                        && let Some(content) = msg.get("content").and_then(Value::as_str)
                    {
                        let norm = content.replace(&self.root_path, "<ROOT>");
                        let norm = regex::Regex::new(r"/relay/[0-9]+\.sock")
                            .unwrap()
                            .replace_all(&norm, "/relay/<PID>.sock")
                            .into_owned();
                        msg.insert("content".into(), json!(norm));
                    }
                }
                v
            })
            .collect()
    }

    async fn wait_next_tick(&self) {
        let before = self.engine_state.borrow().ticks;
        wait_until(5_000, || (self.engine_state.borrow().ticks > before + 1).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
    }

    async fn close_all(mut self, stop_kind: usize) -> (Option<i32>, Vec<String>) {
        match stop_kind % 4 {
            0 => send_sig(self.relay.child.id(), rustix::process::Signal::TERM),
            // Part C: send a second and a third SIGTERM to verify repeated signals do nothing.
            1 => {
                send_sig(self.relay.child.id(), rustix::process::Signal::TERM);
                send_sig(self.relay.child.id(), rustix::process::Signal::TERM);
                send_sig(self.relay.child.id(), rustix::process::Signal::TERM);
            }
            2 => send_sig(self.relay.child.id(), rustix::process::Signal::INT),
            _ => {
                drop(self.relay.stdin.take());
            }
        }
        let code = wait_child_exit(&mut self.relay.child, 10_000).await.code();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let stderr = self.relay.take_stderr();
        assert!(read_dir_sorted(&self.relay_dir).unwrap_or_default().is_empty(), "relay sockets left behind");
        assert!(proxy_rows(&self.home1).is_empty(), "home1 proxy rows left behind");
        assert!(proxy_rows(&self.home2).is_empty(), "home2 proxy rows left behind");
        let _ = self.outbox_srv.close().await;
        self.a1.close().await;
        self.a2.close().await;
        self.a3.close().await;
        self.engine.stop();
        (code, stderr)
    }
}

#[cfg(unix)]
fn test_compare_rust_and_bun_relay_200_sequences() {
    run_local_with(300, async {
        let base = baseline_root();
        let bun_bin = find_bun_bin();
        let relay_ts = join(&[&base, "bridge", "src", "relay.ts"]);
        let rust_exe = path_str(own_program().expect("own_program"));
        let seed: u64 = std::env::var("ASB_RELAY_COMPARE_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(50_012_026);
        let mut rng = Rng(seed);
        let mut sequences = 0usize;

        // --- Part A: 15 startup/invalid-env/deleted-dir/stop-mode sequences ---
        let bad_envs: &[(&str, &str, &str)] = &[
            ("http://localhost:1", SOURCE_TOKEN, "/tmp"),
            ("http://127.0.0.1:0", SOURCE_TOKEN, "/tmp"),
            ("https://127.0.0.1:4629", SOURCE_TOKEN, "/tmp"),
            ("http://127.0.0.1:4629", "short", "/tmp"),
            ("http://127.0.0.1:4629", &"A".repeat(64), "/tmp"),
            ("http://127.0.0.1:4629", SOURCE_TOKEN, "relative/relay"),
        ];
        for (url, tok, dir) in bad_envs {
            let run_bad = |prog: &str, args: &[&str]| {
                Command::new(prog)
                    .args(args)
                    .env("ASB_ENGINE_URL", url)
                    .env("ASB_SOURCE_TOKEN", tok)
                    .env("ASB_RELAY_DIR", dir)
                    .stdin(Stdio::null())
                    .output()
                    .unwrap()
            };
            let b = run_bad(&bun_bin, &[&relay_ts]);
            let r = run_bad(&rust_exe, &["--run-relay"]);
            assert_eq!(r.status.code(), b.status.code(), "seq {sequences} bad env exit");
            assert_eq!(r.stdout, b.stdout, "seq {sequences} bad env stdout");
            assert_eq!(r.stderr, b.stderr, "seq {sequences} bad env stderr");
            sequences += 1;
        }

        // Unreachable engine -> exit 1 + exact stderr.
        {
            let dead = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await.unwrap();
            let dead_port = dead.local_addr().unwrap().port();
            drop(dead);
            let tmp_b = temp_dir("asb-cmp-dead-b-");
            let tmp_r = temp_dir("asb-cmp-dead-r-");
            let b = Command::new(&bun_bin)
                .arg(&relay_ts)
                .env("ASB_ENGINE_URL", format!("http://127.0.0.1:{dead_port}"))
                .env("ASB_SOURCE_TOKEN", SOURCE_TOKEN)
                .env("ASB_RELAY_DIR", join(&[&path_str(tmp_b.path()), "r"]))
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let r = Command::new(&rust_exe)
                .arg("--run-relay")
                .env("ASB_ENGINE_URL", format!("http://127.0.0.1:{dead_port}"))
                .env("ASB_SOURCE_TOKEN", SOURCE_TOKEN)
                .env("ASB_RELAY_DIR", join(&[&path_str(tmp_r.path()), "r"]))
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert_eq!(r.status.code(), b.status.code(), "dead engine exit");
            assert_eq!(r.stdout, b.stdout, "dead engine stdout");
            assert_eq!(r.stderr, b.stderr, "dead engine stderr");
            sequences += 1;
        }

        // Deleted relay dir before SIGTERM (BRR-362) -> both exit 1 with ENOENT on stderr.
        {
            let (s1, s2, s3) = (rng.uuid(), rng.uuid(), rng.uuid());
            let mut bun = CompareSide::start(true, &bun_bin, &relay_ts, &s1, &s2, &s3, 5000).await;
            let mut rust = CompareSide::start(false, &bun_bin, &relay_ts, &s1, &s2, &s3, 5000).await;
            fs::remove_dir_all(&bun.relay_dir).unwrap();
            fs::remove_dir_all(&rust.relay_dir).unwrap();
            send_sig(bun.relay.child.id(), rustix::process::Signal::TERM);
            send_sig(rust.relay.child.id(), rustix::process::Signal::TERM);
            let b_code = wait_child_exit(&mut bun.relay.child, 10_000).await.code();
            let r_code = wait_child_exit(&mut rust.relay.child, 10_000).await.code();
            assert_eq!(r_code, b_code, "BRR-362 exit code");
            assert_eq!(r_code, Some(1));
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(bun.relay.take_stderr().join("\n").contains("ENOENT"));
            assert!(rust.relay.take_stderr().join("\n").contains("ENOENT"));
            let _ = bun.outbox_srv.close().await;
            let _ = rust.outbox_srv.close().await;
            bun.a1.close().await;
            bun.a2.close().await;
            bun.a3.close().await;
            rust.a1.close().await;
            rust.a2.close().await;
            rust.a3.close().await;
            bun.engine.stop();
            rust.engine.stop();
            sequences += 1;
        }

        // --- Part B: 14 full Bun-vs-Rust lifecycles x 15 seeded sequences = 210+ total sequences ---
        let remote_modes = ["auto", "bridge", "native"];
        let statuses = ["idle", "working", "needs-input"];
        let send_outcomes: &[(u16, &str)] = &[
            (200, r#"{"ok":true,"outcome":"socket-written"}"#),
            (200, r#"{"ok":false,"reason":"machine-offline"}"#),
            (200, r#"{"ok":false,"reason":"too-large"}"#),
            (200, r#"{"ok":false,"reason":"rate-limited"}"#),
            (200, r#"{"ok":false,"reason":"refused"}"#),
            (200, r#"{"ok":false,"reason":"unknown"}"#),
            (200, r#"{"ok":false,"reason":"target-unavailable"}"#),
            (403, "{}"),
            (500, "{}"),
        ];

        for life in 0..14usize {
            let (sid1, sid2, sid3) = (rng.uuid(), rng.uuid(), rng.uuid());
            let bun = CompareSide::start(true, &bun_bin, &relay_ts, &sid1, &sid2, &sid3, 120).await;
            let rust = CompareSide::start(false, &bun_bin, &relay_ts, &sid1, &sid2, &sid3, 120).await;

            // Keep track of exact bound sends for follow-up receipts in this lifecycle.
            let mut exact_history: Vec<(String, String, String)> = Vec::new(); // (msg_id, sender_sid, target_which)
            let mut agy_phone_history: Vec<(String, String)> = Vec::new(); // (msg_id, phone_sid)

            for step in 0..15usize {
                let kind = (life * 15 + step) % 10;
                match kind {
                    // 0: Homes + remote peers matrix update -> compare rows, key files, and GET /peers bytes + headers.
                    0 => {
                        let m1 = remote_modes[rng.usize(3)];
                        let m2 = remote_modes[rng.usize(3)];
                        let rc1 = rng.bool();
                        let rc2 = rng.bool();
                        let count = 1 + rng.usize(4);
                        let mut peers_vec = Vec::new();
                        for idx in 0..count {
                            let ag = ["claude", "codex", "phone"][rng.usize(3)];
                            let mid = if rng.bool() { MACHINE_B } else { MACHINE_C };
                            let mname = if mid == MACHINE_B { "Beta" } else { "Gamma" };
                            peers_vec.push(json!({
                                "machineId": mid,
                                "machineName": mname,
                                "online": rng.usize(5) != 0,
                                "sessionId": rng.uuid(),
                                "name": format!("Task-{idx}-{}", rng.usize(9)),
                                "agent": ag,
                                "status": statuses[rng.usize(3)],
                                "remoteControl": rng.bool(),
                            }));
                        }
                        let pv = Value::Array(peers_vec);
                        for side in [&bun, &rust] {
                            let mut st = side.engine_state.borrow_mut();
                            st.fail_peers = false;
                            st.homes = json!([
                                { "path": side.home1, "remoteClaude": m1, "hasRemoteControl": rc1 },
                                { "path": side.home2, "remoteClaude": m2, "hasRemoteControl": rc2 },
                            ]);
                            st.peers = pv.clone();
                        }
                        bun.wait_next_tick().await;
                        rust.wait_next_tick().await;
                        assert_eq!(
                            rust.row_snapshot(&rust.home1),
                            bun.row_snapshot(&bun.home1),
                            "seq {sequences} h1 rows"
                        );
                        assert_eq!(
                            rust.row_snapshot(&rust.home2),
                            bun.row_snapshot(&bun.home2),
                            "seq {sequences} h2 rows"
                        );
                        assert_eq!(rust.key_files(&rust.home1), bun.key_files(&bun.home1), "seq {sequences} h1 keys");
                        assert_eq!(rust.key_files(&rust.home2), bun.key_files(&bun.home2), "seq {sequences} h2 keys");

                        let b_res =
                            http_full(bun.relay.port, "GET", "/peers", Some(&bun.relay.token), None, None).await;
                        let r_res =
                            http_full(rust.relay.port, "GET", "/peers", Some(&rust.relay.token), None, None).await;
                        assert_eq!(r_res, b_res, "seq {sequences} GET /peers");
                    }

                    // 1: v1 POST /deliver (user message or control receipt or invalid phone sender).
                    1 => {
                        let sender_sid = rng.uuid();
                        let msg_id = rng.uuid();
                        let variant = rng.usize(4);
                        let body = match variant {
                            0 => json!({
                                "targetSessionId": sid1,
                                "sender": { "machineId": MACHINE_B, "sessionId": sender_sid, "name": format!("sender-{}", rng.usize(50)), "mode": "prompting", "agent": "codex" },
                                "message": { "msgId": msg_id, "text": format!("hello-v1-{}", rng.usize(1000)), "hopChain": [rng.hop()] }
                            }),
                            1 => json!({
                                "targetSessionId": sid2,
                                "sender": { "machineId": MACHINE_C, "sessionId": sender_sid, "name": "ctrl-sender", "mode": "bypass", "agent": "claude" },
                                "control": { "action": "peer_message_status", "orig_msg_id": rng.uuid(), "status": "delivered" }
                            }),
                            2 => json!({
                                "targetSessionId": sid1,
                                "sender": { "machineId": MACHINE_B, "sessionId": sender_sid, "name": "user", "mode": "unknown", "agent": "phone" },
                                "message": { "msgId": msg_id, "text": "denied phone v1", "hopChain": [] }
                            }),
                            _ => json!({
                                "targetSessionId": rng.uuid(),
                                "sender": { "machineId": MACHINE_B, "sessionId": sender_sid, "name": "missing-target", "mode": "unknown", "agent": "claude" },
                                "message": { "msgId": msg_id, "text": "nobody", "hopChain": [] }
                            }),
                        }
                        .to_string();
                        let b_res =
                            http_full(bun.relay.port, "POST", "/deliver", Some(&bun.relay.token), None, Some(&body))
                                .await;
                        let r_res =
                            http_full(rust.relay.port, "POST", "/deliver", Some(&rust.relay.token), None, Some(&body))
                                .await;
                        assert_eq!(r_res, b_res, "seq {sequences} POST /deliver");
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        assert_eq!(
                            rust.normalize_frames(&rust.a1.frames.borrow()),
                            bun.normalize_frames(&bun.a1.frames.borrow()),
                            "seq {sequences} a1 frames"
                        );
                        assert_eq!(
                            rust.normalize_frames(&rust.a2.frames.borrow()),
                            bun.normalize_frames(&bun.a2.frames.borrow()),
                            "seq {sequences} a2 frames"
                        );
                        assert_eq!(
                            rust.row_snapshot(&rust.home1),
                            bun.row_snapshot(&bun.home1),
                            "seq {sequences} rev rows h1"
                        );
                    }

                    // 2: v2 POST /deliver-bound (valid exact send to a1/a2/a3 or expired/wrong binding).
                    2 => {
                        let sender_sid = rng.uuid();
                        let msg_id = rng.uuid();
                        let which = rng.usize(4);
                        let sender_name = format!("bound-{}", rng.usize(20));
                        let exact_text = format!("exact-{}", rng.usize(1000));
                        let mk_body = |side: &CompareSide| -> String {
                            let (home, ag, target_tag) = match which {
                                0 => (&side.home1, &side.a1, "a1"),
                                1 => (&side.home2, &side.a2, "a2"),
                                2 => (&side.home1, &side.a3, "a3"),
                                _ => (&side.home1, &side.a1, "expired"),
                            };
                            let real_home = path_str(&fs::canonicalize(join(&[home, "sessions"])).unwrap());
                            let exp = if target_tag == "expired" { 1 } else { (js::now_ms() + 15_000) as i64 };
                            json!({
                                "binding": {
                                    "registryHome": real_home,
                                    "runtimeSessionId": ag.session_id,
                                    "pid": ag.pid,
                                    "procStart": ag.proc_start,
                                    "messagingSocketPath": ag.socket_path,
                                    "msgId": msg_id,
                                    "expiresAtMs": exp
                                },
                                "sender": { "machineId": MACHINE_B, "sessionId": sender_sid, "name": sender_name, "mode": "prompting", "agent": "codex" },
                                "message": { "msgId": msg_id, "text": exact_text, "hopChain": [] }
                            })
                            .to_string()
                        };
                        let b_body = mk_body(&bun);
                        let r_body = mk_body(&rust);
                        let b_res = http_full(
                            bun.relay.port,
                            "POST",
                            "/deliver-bound",
                            Some(&bun.relay.token),
                            None,
                            Some(&b_body),
                        )
                        .await;
                        let r_res = http_full(
                            rust.relay.port,
                            "POST",
                            "/deliver-bound",
                            Some(&rust.relay.token),
                            None,
                            Some(&r_body),
                        )
                        .await;
                        assert_eq!(r_res, b_res, "seq {sequences} POST /deliver-bound");
                        if which < 3 {
                            let tag = ["a1", "a2", "a3"][which].to_owned();
                            exact_history.push((msg_id, sender_sid, tag));
                        }
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        assert_eq!(
                            rust.normalize_frames(&rust.a1.frames.borrow()),
                            bun.normalize_frames(&bun.a1.frames.borrow()),
                            "seq {sequences} bound a1"
                        );
                        assert_eq!(
                            rust.normalize_frames(&rust.a2.frames.borrow()),
                            bun.normalize_frames(&bun.a2.frames.borrow()),
                            "seq {sequences} bound a2"
                        );
                        assert_eq!(
                            rust.normalize_frames(&rust.a3.frames.borrow()),
                            bun.normalize_frames(&bun.a3.frames.borrow()),
                            "seq {sequences} bound a3"
                        );
                    }

                    // 3: v2 POST /deliver-bound with phoneInput (agy phone-input, Linux Claude refusal, too-large agy).
                    3 => {
                        let phone_sid = rng.uuid();
                        let msg_id = rng.uuid();
                        let mode = rng.usize(3);
                        let pi = if mode == 2 { "x".repeat(6001) } else { format!("phone-msg-{}", rng.usize(999)) };
                        let mk_body = |side: &CompareSide| -> String {
                            let ag = if mode == 1 { &side.a1 } else { &side.a3 };
                            let real_home = path_str(&fs::canonicalize(join(&[&side.home1, "sessions"])).unwrap());
                            json!({
                                "binding": {
                                    "registryHome": real_home,
                                    "runtimeSessionId": ag.session_id,
                                    "pid": ag.pid,
                                    "procStart": ag.proc_start,
                                    "messagingSocketPath": ag.socket_path,
                                    "msgId": msg_id,
                                    "expiresAtMs": (js::now_ms() + 15_000) as i64
                                },
                                "sender": { "machineId": MACHINE_A, "sessionId": phone_sid, "name": "user", "mode": "unknown", "agent": "phone" },
                                "message": { "msgId": msg_id, "text": "fallback", "hopChain": [] },
                                "phoneInput": pi
                            })
                            .to_string()
                        };
                        let b_res = http_full(
                            bun.relay.port,
                            "POST",
                            "/deliver-bound",
                            Some(&bun.relay.token),
                            None,
                            Some(&mk_body(&bun)),
                        )
                        .await;
                        let r_res = http_full(
                            rust.relay.port,
                            "POST",
                            "/deliver-bound",
                            Some(&rust.relay.token),
                            None,
                            Some(&mk_body(&rust)),
                        )
                        .await;
                        assert_eq!(r_res, b_res, "seq {sequences} phoneInput");
                        if mode == 0 {
                            agy_phone_history.push((msg_id, phone_sid));
                        }
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        assert_eq!(
                            rust.normalize_frames(&rust.a3.frames.borrow()),
                            bun.normalize_frames(&bun.a3.frames.borrow()),
                            "seq {sequences} phoneInput a3"
                        );
                    }

                    // 4: Local session writes a user frame to a non-phone proxy row with varied engine replies.
                    4 => {
                        let target_b =
                            proxy_rows(&bun.home1).into_iter().find(|p| !p.name.to_string_lossy().starts_with("user"));
                        let target_r = target_b
                            .as_ref()
                            .and_then(|pb| proxy_rows(&rust.home1).into_iter().find(|p| p.session_id == pb.session_id));
                        if let (Some(pb), Some(pr)) = (target_b, target_r) {
                            let (code, body_reply) = send_outcomes[rng.usize(send_outcomes.len())];
                            for side in [&bun, &rust] {
                                let mut st = side.engine_state.borrow_mut();
                                st.send_reply = (code, body_reply.to_owned());
                                st.calls.clear();
                            }
                            let msg_id = rng.uuid();
                            let hop = rng.hop();
                            let text_body = format!("body-{} <\\/cross-session-message> end", rng.usize(1000));
                            let send_one = |side: &CompareSide, row: &asb_bridge::peer::Peer| {
                                let s = Sender {
                                    address: &side.a1.address,
                                    name: "cl-one",
                                    session_id: &side.a1.session_id,
                                    mode: "bypass",
                                    token: None,
                                };
                                let frame = user_frame(
                                    &row.session_id,
                                    &s,
                                    &msg_id,
                                    &Units::from(text_body.as_str()),
                                    std::slice::from_ref(&hop),
                                );
                                let home = side.home1.clone();
                                let row = row.clone();
                                async move {
                                    assert!(send_frames(&home, &row, &[frame], SendOptions::default()).await.unwrap());
                                }
                            };
                            send_one(&bun, &pb).await;
                            send_one(&rust, &pr).await;
                            wait_until(5_000, || {
                                (!bun.engine_state.borrow().calls.is_empty()
                                    && !rust.engine_state.borrow().calls.is_empty())
                                .then_some(())
                            })
                            .await;
                            tokio::time::sleep(Duration::from_millis(80)).await;
                            assert_eq!(
                                rust.engine_state.borrow().calls,
                                bun.engine_state.borrow().calls,
                                "seq {sequences} forward engine calls"
                            );
                            assert_eq!(
                                rust.normalize_frames(&rust.a1.frames.borrow()),
                                bun.normalize_frames(&bun.a1.frames.borrow()),
                                "seq {sequences} refusal frames"
                            );
                            assert_eq!(
                                rust.relay.take_stderr(),
                                bun.relay.take_stderr(),
                                "seq {sequences} forward stderr"
                            );
                        }
                    }

                    // 5: Exact, forged, legacy, or mixed receipt written to a reverse row.
                    5 => {
                        if let Some((orig_id, sender_sid, target_tag)) = exact_history.last().cloned() {
                            let row_b = proxy_rows(&bun.home1)
                                .into_iter()
                                .chain(proxy_rows(&bun.home2))
                                .find(|p| p.session_id == sender_sid);
                            let row_r = proxy_rows(&rust.home1)
                                .into_iter()
                                .chain(proxy_rows(&rust.home2))
                                .find(|p| p.session_id == sender_sid);
                            if let (Some(rb), Some(rr)) = (row_b, row_r) {
                                for side in [&bun, &rust] {
                                    let mut st = side.engine_state.borrow_mut();
                                    st.send_reply = (200, r#"{"ok":true,"outcome":"socket-written"}"#.into());
                                    st.calls.clear();
                                }
                                let legacy_id = rng.uuid();
                                let is_mixed = rng.bool();
                                let send_rcpt = |side: &CompareSide, row: &asb_bridge::peer::Peer| {
                                    let (home, from_addr) = match target_tag.as_str() {
                                        "a2" => (side.home2.clone(), side.a2.address.clone()),
                                        "a3" => (side.home1.clone(), side.a3.address.clone()),
                                        _ => (side.home1.clone(), side.a1.address.clone()),
                                    };
                                    let frame = if is_mixed {
                                        Lossless::from(json!({
                                            "msgV": 1, "type": "control", "msg_id": random_uuid(), "from": from_addr,
                                            "session_id": sender_sid, "action": "peer_message_status", "orig_msg_id": legacy_id,
                                            "status": "dropped", "drop_reason": "queue-full", "dropped_msg_ids": [orig_id, legacy_id]
                                        }))
                                    } else {
                                        Lossless::from(json!({
                                            "msgV": 1, "type": "control", "msg_id": random_uuid(), "from": from_addr,
                                            "session_id": sender_sid, "action": "peer_message_status", "orig_msg_id": orig_id,
                                            "status": "delivered"
                                        }))
                                    };
                                    let row = row.clone();
                                    async move {
                                        assert!(
                                            send_frames(&home, &row, &[frame], SendOptions::default()).await.unwrap()
                                        );
                                    }
                                };
                                send_rcpt(&bun, &rb).await;
                                send_rcpt(&rust, &rr).await;
                                let want_calls = if is_mixed { 2 } else { 1 };
                                wait_until(5_000, || {
                                    (bun.engine_state.borrow().calls.len() >= want_calls
                                        && rust.engine_state.borrow().calls.len() >= want_calls)
                                        .then_some(())
                                })
                                .await;
                                tokio::time::sleep(Duration::from_millis(50)).await;
                                let mut b_calls = bun.engine_state.borrow().calls.clone();
                                let mut r_calls = rust.engine_state.borrow().calls.clone();
                                // Mixed receipts fire exact and legacy concurrently, so sort only for concurrent mixed frames.
                                if is_mixed {
                                    b_calls.sort();
                                    r_calls.sort();
                                }
                                assert_eq!(r_calls, b_calls, "seq {sequences} receipt calls");
                            }
                        }
                    }

                    // 6: Matched agy phone drop + ignored user frame on phone reverse row.
                    6 => {
                        if let Some((agy_mid, phone_sid)) = agy_phone_history.pop() {
                            let pb = proxy_rows(&bun.home1).into_iter().find(|p| p.session_id == phone_sid);
                            let pr = proxy_rows(&rust.home1).into_iter().find(|p| p.session_id == phone_sid);
                            if let (Some(rb), Some(rr)) = (pb, pr) {
                                for side in [&bun, &rust] {
                                    side.engine_state.borrow_mut().calls.clear();
                                }
                                for (side, row) in [(&bun, &rb), (&rust, &rr)] {
                                    let drop_frame = Lossless::from(json!({
                                        "msgV": 1, "type": "control", "msg_id": random_uuid(), "from": side.a3.address,
                                        "session_id": phone_sid, "action": "peer_message_status", "orig_msg_id": agy_mid,
                                        "status": "dropped", "drop_reason": "paste-unverified"
                                    }));
                                    assert!(
                                        send_frames(&side.home1, row, &[drop_frame], SendOptions::default())
                                            .await
                                            .unwrap()
                                    );
                                }
                                wait_until(5_000, || {
                                    (!bun.engine_state.borrow().calls.is_empty()
                                        && !rust.engine_state.borrow().calls.is_empty())
                                    .then_some(())
                                })
                                .await;
                                assert_eq!(
                                    rust.engine_state.borrow().calls,
                                    bun.engine_state.borrow().calls,
                                    "seq {sequences} agy drop"
                                );
                            }
                        }
                    }

                    // 7: POST /outbox (valid applied: 1, missing socket -> not-sent, or invalid schema -> 400).
                    7 => {
                        let mode = rng.usize(3);
                        let exact_rcpt = json!({
                            "runtimeSessionId": rng.uuid(), "pid": 4242, "procStart": "4242000",
                            "reference": format!("asb:1/{MACHINE_B}/x"), "msgIds": [rng.uuid()], "status": "delivered"
                        });
                        let mk_body = |side: &CompareSide| {
                            match mode {
                            0 => json!({ "configDir": side.home1, "messagingSocketPath": join(&[&side.sock_dir, "ob.sock"]), "request": { "exactReceipt": exact_rcpt } }).to_string(),
                            1 => json!({ "configDir": side.home1, "messagingSocketPath": join(&[&side.sock_dir, "missing.sock"]), "request": { "exactReceipt": exact_rcpt } }).to_string(),
                            _ => json!({ "configDir": "relative", "messagingSocketPath": "x", "request": { "exactReceipt": exact_rcpt } }).to_string(),
                        }
                        };
                        let b_res = http_full(
                            bun.relay.port,
                            "POST",
                            "/outbox",
                            Some(&bun.relay.token),
                            None,
                            Some(&mk_body(&bun)),
                        )
                        .await;
                        let r_res = http_full(
                            rust.relay.port,
                            "POST",
                            "/outbox",
                            Some(&rust.relay.token),
                            None,
                            Some(&mk_body(&rust)),
                        )
                        .await;
                        assert_eq!(r_res, b_res, "seq {sequences} /outbox");
                    }

                    // 8: HTTP edge cases (401 auth/host, 404 method/path + /peers/ + //peers + /deliver/, path norm, 413 CL & chunked).
                    8 => {
                        let edge = rng.usize(9);
                        match edge {
                            0 => {
                                let b = http_full(bun.relay.port, "GET", "/peers", Some("wrong"), None, None).await;
                                let r = http_full(rust.relay.port, "GET", "/peers", Some("wrong"), None, None).await;
                                assert_eq!(r, b, "seq {sequences} 401 bad token");
                            }
                            1 => {
                                let b = http_full(
                                    bun.relay.port,
                                    "GET",
                                    "/peers",
                                    Some(&bun.relay.token),
                                    Some("localhost:1"),
                                    None,
                                )
                                .await;
                                let r = http_full(
                                    rust.relay.port,
                                    "GET",
                                    "/peers",
                                    Some(&rust.relay.token),
                                    Some("localhost:1"),
                                    None,
                                )
                                .await;
                                assert_eq!(r, b, "seq {sequences} 401 bad host");
                            }
                            2 => {
                                let b = http_full(
                                    bun.relay.port,
                                    "GET",
                                    "/a/../peers?x=1",
                                    Some(&bun.relay.token),
                                    None,
                                    None,
                                )
                                .await;
                                let r = http_full(
                                    rust.relay.port,
                                    "GET",
                                    "/a/../peers?x=1",
                                    Some(&rust.relay.token),
                                    None,
                                    None,
                                )
                                .await;
                                assert_eq!(r, b, "seq {sequences} path norm");
                            }
                            3 => {
                                let b = http_full(
                                    bun.relay.port,
                                    "POST",
                                    "/nope",
                                    Some(&bun.relay.token),
                                    None,
                                    Some("{}"),
                                )
                                .await;
                                let r = http_full(
                                    rust.relay.port,
                                    "POST",
                                    "/nope",
                                    Some(&rust.relay.token),
                                    None,
                                    Some("{}"),
                                )
                                .await;
                                assert_eq!(r, b, "seq {sequences} 404");
                            }
                            4 => {
                                let b_req = format!(
                                    "POST /deliver HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 2098177\r\n\r\n",
                                    bun.relay.port
                                );
                                let r_req = format!(
                                    "POST /deliver HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 2098177\r\n\r\n",
                                    rust.relay.port
                                );
                                let (bs, bh, bb) = raw_http(bun.relay.port, b_req.as_bytes()).await;
                                let (rs, rh, rb) = raw_http(rust.relay.port, r_req.as_bytes()).await;
                                assert_eq!(
                                    (rs, rh.to_ascii_lowercase().contains("connection: close"), rb),
                                    (bs, bh.to_ascii_lowercase().contains("connection: close"), bb),
                                    "seq {sequences} 413 CL"
                                );
                            }
                            5 => {
                                let b = http_full(bun.relay.port, "GET", "/peers/", Some(&bun.relay.token), None, None)
                                    .await;
                                let r =
                                    http_full(rust.relay.port, "GET", "/peers/", Some(&rust.relay.token), None, None)
                                        .await;
                                assert_eq!(r, b, "seq {sequences} 404 /peers/");
                            }
                            6 => {
                                let b = http_full(bun.relay.port, "GET", "//peers", Some(&bun.relay.token), None, None)
                                    .await;
                                let r =
                                    http_full(rust.relay.port, "GET", "//peers", Some(&rust.relay.token), None, None)
                                        .await;
                                assert_eq!(r, b, "seq {sequences} 404 //peers");
                            }
                            7 => {
                                let b = http_full(
                                    bun.relay.port,
                                    "POST",
                                    "/deliver/",
                                    Some(&bun.relay.token),
                                    None,
                                    Some("{}"),
                                )
                                .await;
                                let r = http_full(
                                    rust.relay.port,
                                    "POST",
                                    "/deliver/",
                                    Some(&rust.relay.token),
                                    None,
                                    Some("{}"),
                                )
                                .await;
                                assert_eq!(r, b, "seq {sequences} 404 /deliver/");
                            }
                            _ => {
                                let half1 = "a".repeat(1_049_089);
                                let half2 = "b".repeat(1_049_088);
                                let chunked_body = format!("100201\r\n{half1}\r\n100200\r\n{half2}\r\n0\r\n\r\n");
                                let b_req = format!(
                                    "POST /deliver HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nTransfer-Encoding: chunked\r\n\r\n{chunked_body}",
                                    bun.relay.port, bun.relay.token
                                );
                                let r_req = format!(
                                    "POST /deliver HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nTransfer-Encoding: chunked\r\n\r\n{chunked_body}",
                                    rust.relay.port, rust.relay.token
                                );
                                let (bs, bh, bb) = raw_http(bun.relay.port, b_req.as_bytes()).await;
                                let (rs, rh, rb) = raw_http(rust.relay.port, r_req.as_bytes()).await;
                                assert_eq!(
                                    (rs, rh.to_ascii_lowercase().contains("connection: close"), rb),
                                    (bs, bh.to_ascii_lowercase().contains("connection: close"), bb),
                                    "seq {sequences} 413 chunked"
                                );
                            }
                        }
                    }

                    // 9: Partial refresh (BRR-363: valid homes + bad remote-peers) and recovery.
                    _ => {
                        for side in [&bun, &rust] {
                            side.engine_state.borrow_mut().fail_peers = true;
                        }
                        bun.wait_next_tick().await;
                        rust.wait_next_tick().await;
                        assert_eq!(
                            rust.row_snapshot(&rust.home1),
                            bun.row_snapshot(&bun.home1),
                            "seq {sequences} partial h1"
                        );
                        for side in [&bun, &rust] {
                            side.engine_state.borrow_mut().fail_peers = false;
                        }
                    }
                }
                sequences += 1;
            }

            let (b_code, b_err) = bun.close_all(life).await;
            let (r_code, r_err) = rust.close_all(life).await;
            assert_eq!(r_code, b_code, "life {life} exit code");
            assert_eq!(r_err, b_err, "life {life} stderr");
        }

        // --- Part C: extra scenarios from notes-1 (hanging route + fast 500, unwritable sessions dir with zero socket leak, stop/EOF during delivery) ---
        {
            use std::os::unix::fs::PermissionsExt as _;

            // C1: One engine route fails at once while the other hangs -> both Bun and Rust retry quickly (< 2.5 s).
            let run_hang_side = |is_bun: bool| {
                let bun_bin = bun_bin.clone();
                let relay_ts = relay_ts.clone();
                let rust_exe = rust_exe.clone();
                async move {
                    let root = temp_dir("asb-cmp-c1-");
                    let r = path_str(root.path());
                    let rdir = join(&[&r, "relay"]);
                    let hits = Rc::new(Cell::new(0usize));
                    let hh = Rc::clone(&hits);
                    let eng = FakeHttpServer::start(Rc::new(move |_m, target, tok, _b| {
                        let hh = Rc::clone(&hh);
                        let target = target.to_owned();
                        let tok = tok.to_owned();
                        Box::pin(async move {
                            if tok != SOURCE_TOKEN {
                                return (403, String::new());
                            }
                            if target == "/api/relay/homes" {
                                let n = hh.get() + 1;
                                hh.set(n);
                                if n == 1 {
                                    return (
                                        200,
                                        json!({ "machineId": MACHINE_A, "machineName": "alpha", "homes": [] })
                                            .to_string(),
                                    );
                                }
                                return (500, "{}".into());
                            }
                            tokio::time::sleep(Duration::from_secs(60)).await;
                            (200, r#"{"peers":[]}"#.into())
                        })
                    }))
                    .await;
                    let mut rel = if is_bun {
                        let script = format!(
                            "import {{ main }} from {}; await main(120, 'linux');",
                            serde_json::to_string(&relay_ts).unwrap()
                        );
                        CapturedRelay::spawn(&bun_bin, &["-e".into(), script], eng.port, &rdir, &[]).await
                    } else {
                        CapturedRelay::spawn(
                            &rust_exe,
                            &["--run-relay".into(), "--refresh-ms".into(), "120".into()],
                            eng.port,
                            &rdir,
                            &[],
                        )
                        .await
                    };
                    wait_until(2_500, || (hits.get() >= 4).then_some(())).await;
                    send_sig(rel.child.id(), rustix::process::Signal::TERM);
                    let code = wait_child_exit(&mut rel.child, 10_000).await.code();
                    eng.stop();
                    code
                }
            };
            assert_eq!(run_hang_side(false).await, run_hang_side(true).await);
            sequences += 1;

            // C2: Unwritable sessions dir (`0o500`) -> both log `ASB relay: cannot write a proxy row.` and leak 0 `.sock` files.
            let ro_peer_sid = rng.uuid();
            let run_ro_side = |is_bun: bool| {
                let bun_bin = bun_bin.clone();
                let relay_ts = relay_ts.clone();
                let rust_exe = rust_exe.clone();
                let peer_sid = ro_peer_sid.clone();
                async move {
                    let root = temp_dir("asb-cmp-c2-");
                    let r = path_str(root.path());
                    let home = join(&[&r, "h"]);
                    let sessions = join(&[&home, "sessions"]);
                    let rdir = join(&[&r, "relay"]);
                    make_dir(&sessions);
                    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o500)).unwrap();
                    let hc = home.clone();
                    let ps = peer_sid.clone();
                    let eng = FakeHttpServer::start(Rc::new(move |_m, target, tok, _b| {
                        let hc = hc.clone();
                        let ps = ps.clone();
                        let target = target.to_owned();
                        let tok = tok.to_owned();
                        Box::pin(async move {
                            if tok != SOURCE_TOKEN {
                                return (403, String::new());
                            }
                            if target == "/api/relay/homes" {
                                return (200, json!({ "machineId": MACHINE_A, "machineName": "alpha", "homes": [{ "path": hc, "remoteClaude": "auto", "hasRemoteControl": false }] }).to_string());
                            }
                            (200, json!({ "peers": [{ "machineId": MACHINE_B, "machineName": "beta", "online": true, "sessionId": ps, "name": "ro-task", "agent": "codex", "status": "idle", "remoteControl": false }] }).to_string())
                        })
                    }))
                    .await;
                    let mut rel = if is_bun {
                        let script = format!(
                            "import {{ main }} from {}; await main(120, 'linux');",
                            serde_json::to_string(&relay_ts).unwrap()
                        );
                        CapturedRelay::spawn(&bun_bin, &["-e".into(), script], eng.port, &rdir, &[]).await
                    } else {
                        CapturedRelay::spawn(
                            &rust_exe,
                            &["--run-relay".into(), "--refresh-ms".into(), "120".into()],
                            eng.port,
                            &rdir,
                            &[],
                        )
                        .await
                    };
                    wait_until(5_000, || {
                        rel.stderr_lines
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|l| l == "ASB relay: cannot write a proxy row.")
                            .then_some(())
                    })
                    .await;
                    assert!(read_dir_sorted(&rdir).unwrap().is_empty(), "C2: leaked socket file after add_row failure");
                    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
                    send_sig(rel.child.id(), rustix::process::Signal::TERM);
                    let code = wait_child_exit(&mut rel.child, 10_000).await.code();
                    eng.stop();
                    code
                }
            };
            assert_eq!(run_ro_side(false).await, run_ro_side(true).await);
            sequences += 1;

            // C3: Stop (SIGTERM) and stdin EOF while a `/deliver` request is in flight -> clean exit 0, 0 leftover rows/sockets.
            for use_eof in [false, true] {
                let (s1, s2, s3) = (rng.uuid(), rng.uuid(), rng.uuid());
                let mut bun = CompareSide::start(true, &bun_bin, &relay_ts, &s1, &s2, &s3, 5000).await;
                let mut rust = CompareSide::start(false, &bun_bin, &relay_ts, &s1, &s2, &s3, 5000).await;
                let body = json!({
                    "targetSessionId": s1,
                    "sender": { "machineId": MACHINE_B, "sessionId": rng.uuid(), "name": "mid-stop", "mode": "prompting", "agent": "codex" },
                    "message": { "msgId": rng.uuid(), "text": "in-flight", "hopChain": [] }
                })
                .to_string();
                let b_del = spawn_local({
                    let port = bun.relay.port;
                    let tok = bun.relay.token.clone();
                    let b = body.clone();
                    async move {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            http_full(port, "POST", "/deliver", Some(&tok), None, Some(&b)),
                        )
                        .await;
                    }
                });
                let r_del = spawn_local({
                    let port = rust.relay.port;
                    let tok = rust.relay.token.clone();
                    async move {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            http_full(port, "POST", "/deliver", Some(&tok), None, Some(&body)),
                        )
                        .await;
                    }
                });
                if use_eof {
                    drop(bun.relay.stdin.take());
                    drop(rust.relay.stdin.take());
                } else {
                    send_sig(bun.relay.child.id(), rustix::process::Signal::TERM);
                    send_sig(rust.relay.child.id(), rustix::process::Signal::TERM);
                }
                let b_code = wait_child_exit(&mut bun.relay.child, 10_000).await.code();
                let r_code = wait_child_exit(&mut rust.relay.child, 10_000).await.code();
                let _ = b_del.await;
                let _ = r_del.await;
                assert_eq!(r_code, b_code, "C3 stop during delivery exit");
                assert_eq!(r_code, Some(0));
                assert!(read_dir_sorted(&bun.relay_dir).unwrap().is_empty());
                assert!(read_dir_sorted(&rust.relay_dir).unwrap().is_empty());
                assert!(proxy_rows(&bun.home1).is_empty());
                assert!(proxy_rows(&rust.home1).is_empty());
                let _ = bun.outbox_srv.close().await;
                let _ = rust.outbox_srv.close().await;
                bun.a1.close().await;
                bun.a2.close().await;
                bun.a3.close().await;
                rust.a1.close().await;
                rust.a2.close().await;
                rust.a3.close().await;
                bun.engine.stop();
                rust.engine.stop();
                sequences += 1;
            }
        }

        assert!(sequences >= 200, "expected >= 200 sequences, ran {sequences}");
        println!("compare_rust_and_bun_relay_200_sequences: {sequences} sequences matched with 0 diffs (seed={seed})");
    });
}

// --- Ignored Test 10: Real 1.26.0 engine (`src/machine-relay.mjs`) driving our Rust relay under Node.js ---

#[cfg(unix)]
fn test_interop_rust_relay_with_baseline_1_26_machine_relay_engine() {
    let base = baseline_root();
    let rust_exe = path_str(own_program().expect("own_program"));
    let root = temp_dir("asb-interop-126-");
    let r = path_str(root.path());
    let script = concat!(
        "import assert from 'node:assert/strict';\n",
        "import { spawn as spawnProcess } from 'node:child_process';\n",
        "import { randomUUID } from 'node:crypto';\n",
        "import fs from 'node:fs';\n",
        "import http from 'node:http';\n",
        "import net from 'node:net';\n",
        "import path from 'node:path';\n",
        "import { pathToFileURL } from 'node:url';\n",
        "const base = process.env.ASB_BASELINE;\n",
        "const rustExe = process.env.ASB_TEST_RUST_RELAY;\n",
        "const root = process.env.ASB_TEST_ROOT;\n",
        "const mod = await import(pathToFileURL(path.join(base, 'src/machine-relay.mjs')).href);\n",
        "const homeDir = path.join(root, 'home');\n",
        "const runtimeDir = path.join(root, 'run');\n",
        "const claudeDir = path.join(homeDir, '.claude');\n",
        "for (const d of [homeDir, runtimeDir, claudeDir, path.join(claudeDir, 'sessions')]) fs.mkdirSync(d, { recursive: true, mode: 0o700 });\n",
        "const sid = randomUUID();\n",
        "const sockPath = path.join(runtimeDir, `${process.pid}.sock`);\n",
        "const frames = [];\n",
        "const sockSrv = net.createServer((c) => {\n",
        "  let buf = '';\n",
        "  c.setEncoding('utf8');\n",
        "  c.on('data', (d) => {\n",
        "    buf += d;\n",
        "    for (let i; (i = buf.indexOf('\\n')) >= 0; ) { frames.push(JSON.parse(buf.slice(0, i))); buf = buf.slice(i + 1); }\n",
        "  });\n",
        "});\n",
        "await new Promise((res) => sockSrv.listen(sockPath, res));\n",
        "fs.chmodSync(sockPath, 0o600);\n",
        "const stat = fs.readFileSync(`/proc/${process.pid}/stat`, 'utf8');\n",
        "const procStart = stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19];\n",
        "fs.writeFileSync(path.join(claudeDir, 'sessions', `${process.pid}.json`), JSON.stringify({\n",
        "  pid: process.pid, sessionId: sid, cwd: '', name: 'interop-session', startedAt: 1, procStart,\n",
        "  peerProtocol: 1, kind: 'interactive', entrypoint: 'cli', messagingSocketPath: sockPath, status: 'idle', statusUpdatedAt: 1, peerFeatures: []\n",
        "}), { mode: 0o600 });\n",
        "const sourceToken = 'd'.repeat(64);\n",
        "const B = 'b'.repeat(16);\n",
        "let homesReply = { machineId: 'a'.repeat(16), machineName: 'alpha', homes: [{ path: claudeDir, remoteClaude: 'auto', hasRemoteControl: false }] };\n",
        "const server = http.createServer((req, res) => {\n",
        "  if (req.headers['x-asb-source-token'] !== sourceToken) { res.writeHead(403); res.end(); return; }\n",
        "  res.writeHead(200, { 'content-type': 'application/json' });\n",
        "  if (req.url === '/api/relay/homes') res.end(JSON.stringify(homesReply));\n",
        "  else res.end(JSON.stringify({ peers: [] }));\n",
        "});\n",
        "await new Promise((res) => server.listen(0, '127.0.0.1', res));\n",
        "const port = server.address().port;\n",
        "const spawned = [];\n",
        "const group = { self: () => ({ machineId: 'a'.repeat(16) }), selfName: () => 'alpha', peerStates: () => [{ member: { machineId: B, name: 'beta', certFingerprint: 'b'.repeat(64) }, online: true, lastAddress: '' }], tls: async () => ({}) };\n",
        "const sup = mod.createRelaySupervisor({\n",
        "  group, port, sourceToken, root: base,\n",
        "  env: { ...process.env, HOME: homeDir, XDG_RUNTIME_DIR: runtimeDir },\n",
        "  request: async () => ({ status: 200, body: { peers: [] } }),\n",
        "  spawn: (_prog, _args, opts) => { const c = spawnProcess(rustExe, ['--run-relay'], opts); spawned.push(c); return c; },\n",
        "  firstLineMs: 10000, stopMs: 5000,\n",
        "});\n",
        "try {\n",
        "  await sup.start();\n",
        "  assert.equal(sup.running(), true);\n",
        "  const peers = await sup.peerPeers();\n",
        "  assert.equal(peers.status, 200);\n",
        "  assert.equal(peers.body.peers.length, 1);\n",
        "  assert.equal(peers.body.peers[0].sessionId, sid);\n",
        "  const del1 = await sup.peerDeliver({\n",
        "    targetSessionId: sid,\n",
        "    sender: { machineId: B, sessionId: randomUUID(), name: 'remote-beta', mode: 'prompting', agent: 'claude' },\n",
        "    message: { msgId: randomUUID(), text: 'hello from 1.26.0 engine', hopChain: [] },\n",
        "  }, 'b'.repeat(64));\n",
        "  assert.deepEqual(del1, { status: 200, body: { ok: true, outcome: 'socket-written' } });\n",
        "  const deadline = Date.now() + 5000;\n",
        "  while (frames.length === 0 && Date.now() < deadline) await new Promise((r) => setTimeout(r, 20));\n",
        "  assert.equal(frames.length, 1);\n",
        "  assert.ok(frames[0].message.content.includes('hello from 1.26.0 engine'));\n",
        "  spawned[0].kill('SIGKILL');\n",
        "  const restartDeadline = Date.now() + 5000;\n",
        "  while ((spawned.length < 2 || !sup.running()) && Date.now() < restartDeadline) await new Promise((r) => setTimeout(r, 20));\n",
        "  assert.equal(sup.running(), true);\n",
        "  const del2 = await sup.peerDeliver({\n",
        "    targetSessionId: sid,\n",
        "    sender: { machineId: B, sessionId: randomUUID(), name: 'remote-beta', mode: 'prompting', agent: 'claude' },\n",
        "    message: { msgId: randomUUID(), text: 'after restart from 1.26.0', hopChain: [] },\n",
        "  }, 'b'.repeat(64));\n",
        "  assert.deepEqual(del2, { status: 200, body: { ok: true, outcome: 'socket-written' } });\n",
        "  const d2 = Date.now() + 5000;\n",
        "  while (frames.length < 2 && Date.now() < d2) await new Promise((r) => setTimeout(r, 20));\n",
        "  assert.ok(frames[1].message.content.includes('after restart from 1.26.0'));\n",
        "  await sup.stop();\n",
        "  assert.equal(sup.running(), false);\n",
        "  assert.deepEqual(fs.readdirSync(path.join(claudeDir, 'sessions')), [`${process.pid}.json`]);\n",
        "  assert.deepEqual(fs.readdirSync(path.join(runtimeDir, 'asb', 'relay')), []);\n",
        "} finally {\n",
        "  for (const c of spawned) try { c.kill('SIGKILL'); } catch {}\n",
        "  sockSrv.close();\n",
        "  server.close();\n",
        "}\n",
    );
    let out = Command::new("node")
        .args(["--input-type=module", "-e", script])
        .env("ASB_BASELINE", &base)
        .env("ASB_TEST_RUST_RELAY", &rust_exe)
        .env("ASB_TEST_ROOT", &r)
        .output()
        .expect("spawn node for 1.26.0 interop");
    assert!(
        out.status.success(),
        "1.26.0 machine-relay.mjs interop failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.get(1).map(String::as_str) == Some("--stream-json-echo") {
        let mut line = String::new();
        let _ = io::BufReader::new(io::stdin()).read_line(&mut line);
        use std::io::Write as _;
        let _ = io::stdout().write_all(line.as_bytes());
        let _ = io::stdout().flush();
        std::process::exit(0);
    }

    if args.get(1).map(String::as_str) == Some("--run-native-deliver") {
        let pid: u32 = args[2].parse().unwrap();
        let text = Units::from(args[3].as_str());
        let outcome = run_local(deliver_claude_native(pid, None, text, Rc::new(|| Ok(true)))).unwrap();
        let label = match outcome {
            ClaudeNativeOutcome::Sent => "sent",
            ClaudeNativeOutcome::TargetChanged => "target-changed",
            ClaudeNativeOutcome::Fallback => "fallback",
        };
        println!("{label}");
        std::process::exit(0);
    }

    if args.get(1).map(String::as_str) == Some("--run-relay") {
        start(Runtime::Bun);
        let mut refresh_ms = 5_000u64;
        let mut platform = Platform::CURRENT;
        let mut i = 2;
        while i < args.len() {
            match args[i].as_str() {
                "--refresh-ms" if i + 1 < args.len() => {
                    refresh_ms = args[i + 1].parse().unwrap_or(5_000);
                    i += 2;
                }
                "--platform" if i + 1 < args.len() => {
                    platform = match args[i + 1].as_str() {
                        "win32" => Platform::Windows,
                        "darwin" => Platform::MacOs,
                        _ => Platform::Linux,
                    };
                    i += 2;
                }
                _ => i += 1,
            }
        }
        let cfg = RelayConfig { env: current_env(), platform, refresh_ms };
        let code = run_local(run_relay(cfg, asb_bridge::mcp::StdinReader::spawn()));
        exit(code);
    }

    #[cfg(target_os = "linux")]
    let tests: [(&str, bool, fn()); 15] = [
        ("the_relay_refuses_an_invalid_environment", false, test_the_relay_refuses_an_invalid_environment),
        (
            "a_forwarded_message_gets_a_refused_receipt_only_when_it_was_not_sent",
            false,
            test_a_forwarded_message_gets_a_refused_receipt_only_when_it_was_not_sent,
        ),
        (
            "two_relays_carry_a_message_the_reply_a_receipt_and_an_offline_refusal_between_two_homes",
            false,
            test_two_relays_carry_a_message_the_reply_a_receipt_and_an_offline_refusal_between_two_homes,
        ),
        (
            "deliver_bound_writes_one_frame_to_the_bound_record_only_and_receipt_stays_local",
            false,
            test_deliver_bound_writes_one_frame_to_the_bound_record_only_and_receipt_stays_local,
        ),
        (
            "deliver_bound_from_phone_is_write_only_except_for_exact_agy_drop_receipts",
            false,
            test_deliver_bound_from_phone_is_write_only_except_for_exact_agy_drop_receipts,
        ),
        (
            "outbox_writes_the_receipt_of_an_exact_member_send_and_checks_its_body_strictly",
            false,
            test_outbox_writes_the_receipt_of_an_exact_member_send_and_checks_its_body_strictly,
        ),
        (
            "deliver_bound_with_phone_input_sends_phone_input_a_native_line_or_a_peer_message",
            false,
            test_deliver_bound_with_phone_input_sends_phone_input_a_native_line_or_a_peer_message,
        ),
        (
            "deliver_bound_with_phone_input_on_windows_mode_sends_unlabeled_peer_message",
            false,
            test_deliver_bound_with_phone_input_on_windows_mode_sends_unlabeled_peer_message,
        ),
        (
            "http_limits_proxy_env_partial_refresh_and_deleted_relay_dir",
            false,
            test_http_limits_proxy_env_partial_refresh_and_deleted_relay_dir,
        ),
        (
            "notes_1_repairs_leak_try_join_remote_order_bound_500_refusal_rename_and_stale_key",
            false,
            test_notes_1_repairs_leak_try_join_remote_order_bound_500_refusal_rename_and_stale_key,
        ),
        (
            "deliver_claude_native_real_stream_json_pipe_and_relay_phone_input",
            false,
            test_deliver_claude_native_real_stream_json_pipe_and_relay_phone_input,
        ),
        (
            "deliver_claude_native_real_stream_json_socketpair",
            false,
            test_deliver_claude_native_real_stream_json_socketpair,
        ),
        ("deliver_claude_native_real_kitty_tmux_and_pty", false, test_deliver_claude_native_real_kitty_tmux_and_pty),
        ("compare_rust_and_bun_relay_200_sequences", true, test_compare_rust_and_bun_relay_200_sequences),
        (
            "interop_rust_relay_with_baseline_1_26_machine_relay_engine",
            true,
            test_interop_rust_relay_with_baseline_1_26_machine_relay_engine,
        ),
    ];
    #[cfg(all(unix, not(target_os = "linux")))]
    let tests: [(&str, bool, fn()); 12] = [
        ("the_relay_refuses_an_invalid_environment", false, test_the_relay_refuses_an_invalid_environment),
        (
            "a_forwarded_message_gets_a_refused_receipt_only_when_it_was_not_sent",
            false,
            test_a_forwarded_message_gets_a_refused_receipt_only_when_it_was_not_sent,
        ),
        (
            "two_relays_carry_a_message_the_reply_a_receipt_and_an_offline_refusal_between_two_homes",
            false,
            test_two_relays_carry_a_message_the_reply_a_receipt_and_an_offline_refusal_between_two_homes,
        ),
        (
            "deliver_bound_writes_one_frame_to_the_bound_record_only_and_receipt_stays_local",
            false,
            test_deliver_bound_writes_one_frame_to_the_bound_record_only_and_receipt_stays_local,
        ),
        (
            "deliver_bound_from_phone_is_write_only_except_for_exact_agy_drop_receipts",
            false,
            test_deliver_bound_from_phone_is_write_only_except_for_exact_agy_drop_receipts,
        ),
        (
            "outbox_writes_the_receipt_of_an_exact_member_send_and_checks_its_body_strictly",
            false,
            test_outbox_writes_the_receipt_of_an_exact_member_send_and_checks_its_body_strictly,
        ),
        (
            "deliver_bound_with_phone_input_sends_phone_input_a_native_line_or_a_peer_message",
            false,
            test_deliver_bound_with_phone_input_sends_phone_input_a_native_line_or_a_peer_message,
        ),
        (
            "deliver_bound_with_phone_input_on_windows_mode_sends_unlabeled_peer_message",
            false,
            test_deliver_bound_with_phone_input_on_windows_mode_sends_unlabeled_peer_message,
        ),
        (
            "http_limits_proxy_env_partial_refresh_and_deleted_relay_dir",
            false,
            test_http_limits_proxy_env_partial_refresh_and_deleted_relay_dir,
        ),
        (
            "notes_1_repairs_leak_try_join_remote_order_bound_500_refusal_rename_and_stale_key",
            false,
            test_notes_1_repairs_leak_try_join_remote_order_bound_500_refusal_rename_and_stale_key,
        ),
        ("compare_rust_and_bun_relay_200_sequences", true, test_compare_rust_and_bun_relay_200_sequences),
        (
            "interop_rust_relay_with_baseline_1_26_machine_relay_engine",
            true,
            test_interop_rust_relay_with_baseline_1_26_machine_relay_engine,
        ),
    ];
    #[cfg(windows)]
    let tests: [(&str, bool, fn()); 1] = [(
        "windows_relay_creates_row_and_key_delivers_bound_and_cleans_up_on_stdin_eof",
        false,
        test_windows_relay_creates_row_and_key_delivers_bound_and_cleans_up_on_stdin_eof,
    )];
    #[cfg(all(not(unix), not(windows)))]
    let tests: [(&str, bool, fn()); 0] = [];

    let is_ignored_run = args.iter().any(|arg| arg == "--ignored");
    let words: Vec<&String> = args.iter().skip(1).filter(|arg| !arg.starts_with("--")).collect();
    let mut passed = 0;
    for (name, is_ignored, test) in tests {
        if is_ignored == is_ignored_run && (words.is_empty() || words.iter().any(|word| name.contains(word.as_str()))) {
            test();
            println!("test {name} ... ok");
            passed += 1;
        }
    }
    println!("\ntest result: ok. {passed} passed; 0 failed");
}
