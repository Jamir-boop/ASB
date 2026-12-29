//! Real-process integration, pipe-parity, and Node.js extension tests for the Pi sidecar (`harness = false`).
//! Dispatches `<folder>/host.js`, `--fake-pi-parent`, and `--deleted-cwd-child` through `own_program()`
//! with no extra `[[bin]]` target or test-only flags in library code.

#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asb_bridge::bridge::Bridge;
use asb_bridge::peer::{SendOptions, Sender, inbox, peer_address, peers, phone_input_frame, send_frames, user_frame};
use asb_bridge::pi_host::{create_pi_host, run_pi_cli};
use asb_bridge::platform::key_name;
use asb_core::js::{Lossless, Units};
use asb_core::limits::CONNECTOR_LINE;
use asb_core::path::join;
use asb_core::platform::{Env, Platform, Runtime};
use asb_core::platform_paths::{find_executable, pi_bridge_state_dir};
use asb_core::process::random_uuid;
use asb_core::program::{exit, finish, own_program, start};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::task::LocalSet;

const PI_ID: &str = "019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5d";
const PI_ID_2: &str = "019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5e";
const CONNECTOR_PREFIX: &str =
    "[Sent from the connector account Duet 2 (Claude Duet) through ASB. It is an AI account, not the owner.]";
const CONNECTOR_SUFFIX: &str = "[Sent from the connector account Duet 2 (Claude Duet) through ASB. It is an AI account, not the owner. When you reply, also leave a response for this account in its ASB inbox.]";

fn run_local<T>(work: impl std::future::Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let limit = Duration::from_secs(90);
    LocalSet::new().block_on(&runtime, async { tokio::time::timeout(limit, work).await.expect("test timed out") })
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

fn test_env(pairs: &[(&str, &str)]) -> Env {
    let mut env = Env::new();
    for (k, v) in pairs {
        env.insert((*k).into(), (*v).into());
    }
    env
}

fn registry_jsons(config_dir: &str) -> Vec<String> {
    let sessions_dir = join(&[config_dir, "sessions"]);
    asb_core::folder::read_dir_sorted(&sessions_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|n| n.ends_with(".json"))
        .collect()
}

fn wait_until_sync(timeout_ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    cond()
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    #[allow(unsafe_code)]
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(unix)]
fn send_signal(pid: u32, sig: i32) {
    #[allow(unsafe_code)]
    unsafe {
        libc::kill(pid as libc::pid_t, sig);
    }
}

#[cfg(unix)]
fn write_fake_peer_row(claude: &str, pid: u32, name: &str, session_id: &str, entrypoint: &str, sock: &str, cwd: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = join(&[claude, "sessions", &format!("{pid}.json")]);
    let body = json!({
        "pid": pid,
        "name": name,
        "sessionId": session_id,
        "entrypoint": entrypoint,
        "messagingSocketPath": sock,
        "cwd": cwd,
        "status": "idle",
        "peerProtocol": 1
    })
    .to_string();
    fs::write(&path, body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[cfg(unix)]
fn peer_frame_from(
    target_id: &str,
    msg_id: &str,
    sender_sock: &str,
    from_name: &str,
    from_session: &str,
    text: &Units,
) -> Lossless {
    let addr = peer_address(sender_sock);
    let sender = Sender { address: &addr, name: from_name, session_id: from_session, mode: "default", token: None };
    user_frame(target_id, &sender, msg_id, text, &[])
}

/// Captures raw stdout lines from a child process on a background thread.
struct LinePipe {
    lines: Arc<Mutex<Vec<String>>>,
    eof: Arc<Mutex<bool>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl LinePipe {
    fn attach(stdout: std::process::ChildStdout) -> Self {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let eof = Arc::new(Mutex::new(false));
        let l = Arc::clone(&lines);
        let e = Arc::clone(&eof);
        let reader = std::thread::spawn(move || {
            let mut br = io::BufReader::new(stdout);
            let mut buf = String::new();
            loop {
                buf.clear();
                match br.read_line(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = buf.trim_end_matches(&['\r', '\n'][..]).to_owned();
                        l.lock().unwrap().push(trimmed);
                    }
                }
            }
            *e.lock().unwrap() = true;
        });
        Self { lines, eof, reader: Some(reader) }
    }

    fn wait_len(&self, min_len: usize, timeout_ms: u64, ctx: &str) -> Vec<String> {
        let ok =
            wait_until_sync(timeout_ms, || self.lines.lock().unwrap().len() >= min_len || *self.eof.lock().unwrap());
        assert!(ok, "[{ctx}] timed out waiting for {min_len} stdout lines; got {:?}", self.lines.lock().unwrap());
        self.lines.lock().unwrap().clone()
    }

    fn wait_find(&self, timeout_ms: u64, mut pred: impl FnMut(&Value) -> bool) -> Value {
        let mut found = None;
        let ok = wait_until_sync(timeout_ms, || {
            let guard = self.lines.lock().unwrap();
            for line in guard.iter() {
                if let Ok(v) = serde_json::from_str::<Value>(line)
                    && pred(&v)
                {
                    found = Some(v);
                    return true;
                }
            }
            *self.eof.lock().unwrap()
        });
        assert!(ok, "timed out waiting for matching stdout line; got {:?}", self.lines.lock().unwrap());
        found.unwrap_or_else(|| panic!("EOF before matching stdout line; got {:?}", self.lines.lock().unwrap()))
    }

    fn finish(mut self) -> Vec<String> {
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
        self.lines.lock().unwrap().clone()
    }
}

fn wait_child_exit(child: &mut Child, timeout_ms: u64) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child process did not exit within {timeout_ms} ms");
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Stand-in Pi parent for orphan test (`--fake-pi-parent <program> <host_js> <session_id> <cwd>`).
#[cfg(unix)]
fn run_fake_pi_parent(args: &[String]) -> i32 {
    let program = args.get(1).expect("program");
    let host_js = args.get(2).expect("host_js");
    let session_id = args.get(3).expect("session_id");
    let cwd = args.get(4).expect("cwd");
    let mut child = Command::new(program)
        .arg(host_js)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sidecar");
    let child_pid = child.id();
    let mut out = io::stdout().lock();
    writeln!(out, "{}", json!({ "t": "child", "pid": child_pid })).unwrap();
    out.flush().unwrap();
    let mut child_in = child.stdin.take().unwrap();
    let hello = json!({
        "t": "hello",
        "sessionId": session_id,
        "cwd": cwd,
        "title": "OrphanDemo",
        "pid": std::process::id(),
    });
    writeln!(child_in, "{hello}").unwrap();
    child_in.flush().unwrap();
    let mut child_out = child.stdout.take().unwrap();
    let mut buf = [0u8; 4096];
    loop {
        match child_out.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let _ = out.write_all(&buf[..n]);
                let _ = out.flush();
            }
        }
    }
    drop(child_in);
    let _ = child.wait();
    0
}

/// Helper that changes into `args[1]`, removes that directory, and runs `run_pi_cli(&args[2])`.
#[cfg(unix)]
fn run_deleted_cwd_child(args: &[String]) -> i32 {
    let dir = args.get(1).expect("dir");
    let host_js = args.get(2).expect("host_js");
    std::env::set_current_dir(dir).expect("chdir");
    fs::remove_dir(dir).expect("rmdir");
    run_local(run_pi_cli(host_js))
}

#[cfg(unix)]
fn test_pi_sidecar_register_deliver_call_shutdown_and_orphan() {
    use std::os::unix::fs::PermissionsExt as _;

    let exe = path_str(own_program().expect("own_program"));
    let root = temp_dir("asb-pi-proc-");
    let root_s = path_str(root.path());
    let claude = join(&[&root_s, "claude"]);
    let state = join(&[&root_s, "state"]);
    let runtime = join(&[&root_s, "run"]);
    let ext = join(&[&root_s, "ext"]);
    make_dir(&join(&[&claude, "sessions"]));
    make_dir(&state);
    make_dir(&runtime);
    make_dir(&ext);
    let host_js = join(&[&ext, "host.js"]);
    fs::write(&host_js, "// placeholder\n").unwrap();
    fs::write(
        join(&[&ext, "asb-bridge.json"]),
        serde_json::to_string(&json!({ "schema": 1, "claudeConfigDir": claude, "stateDir": state })).unwrap(),
    )
    .unwrap();

    // 1. Full sidecar lifecycle over real OS pipes (`pi.test.ts:312`).
    let mut sidecar = Command::new(&exe)
        .arg(&host_js)
        .env("HOME", &root_s)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("XDG_STATE_HOME", join(&[&root_s, "ignored-state"]))
        .env("CLAUDE_CONFIG_DIR", join(&[&root_s, "ignored-claude"]))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sidecar");
    let sidecar_pid = sidecar.id();
    let mut stdin = sidecar.stdin.take().unwrap();
    let pipe = LinePipe::attach(sidecar.stdout.take().unwrap());

    writeln!(stdin, "{}", json!({ "t": "hello", "sessionId": PI_ID, "cwd": root_s, "title": "Demo", "pid": 1 }))
        .unwrap();
    stdin.flush().unwrap();

    let status_msg = pipe.wait_find(15_000, |v| v.get("t") == Some(&json!("status")));
    let lines = pipe.wait_len(2, 5_000, "sidecar-ready");
    assert_eq!(serde_json::from_str::<Value>(&lines[0]).unwrap(), json!({ "t": "ready" }));
    assert_eq!(status_msg, json!({ "t": "status", "receiver": true, "reason": "" }));

    let reg_path = join(&[&claude, "sessions", &format!("{sidecar_pid}.json")]);
    assert_eq!(fs::metadata(&reg_path).unwrap().permissions().mode() & 0o777, 0o600);
    let record: Value = serde_json::from_str(&fs::read_to_string(&reg_path).unwrap()).unwrap();
    assert_eq!(record["entrypoint"], "pi-asb-bridge");
    assert_eq!(record["sessionId"], PI_ID);
    assert_eq!(record["piSessionId"], PI_ID);
    assert!(record["name"].as_str().unwrap().starts_with("pi-demo"));
    let sock_path = record["messagingSocketPath"].as_str().unwrap().to_owned();
    assert!(Path::new(&sock_path).exists());
    let key_path = join(&[&claude, "sessions", &key_name(sidecar_pid, &sock_path)]);
    // On Unix without a peer token, no key file is written (Windows writes it for named pipes).
    assert!(!Path::new(&key_path).exists());

    // Call status, unknown tool, and bad-args send_message over pipes.
    writeln!(stdin, "{}", json!({ "t": "call", "id": "c1", "tool": "status", "args": {} })).unwrap();
    writeln!(stdin, "{}", json!({ "t": "call", "id": "c2", "tool": "nope" })).unwrap();
    writeln!(stdin, "{}", json!({ "t": "call", "id": "c3", "tool": "send_message", "args": { "text": "" } })).unwrap();
    stdin.flush().unwrap();

    let c1 = pipe.wait_find(10_000, |v| v.get("t") == Some(&json!("result")) && v.get("id") == Some(&json!("c1")));
    assert_eq!(c1["ok"], true);
    let st: Value = serde_json::from_str(c1["text"].as_str().unwrap()).unwrap();
    assert_eq!(st["piSessionId"], PI_ID);
    assert_eq!(st["registered"], true);

    let c2 = pipe.wait_find(10_000, |v| v.get("t") == Some(&json!("result")) && v.get("id") == Some(&json!("c2")));
    assert_eq!(c2, json!({ "t": "result", "id": "c2", "ok": false, "text": "Unknown tool: nope." }));

    let c3 = pipe.wait_find(10_000, |v| v.get("t") == Some(&json!("result")) && v.get("id") == Some(&json!("c3")));
    assert_eq!(c3["ok"], false);
    assert!(c3["text"].as_str().unwrap().contains("too_small"), "unexpected c3: {c3}");

    // Send a peer message from a real Bridge sender to the Pi sidecar over the Unix socket.
    run_local(async {
        let sender_id = random_uuid();
        let sender_state = join(&[&root_s, "sender-state"]);
        let sender_socks = join(&[&root_s, "sender-socks"]);
        make_dir(&sender_state);
        make_dir(&sender_socks);
        let (sender_host, _h) =
            create_pi_host(sender_id.clone(), Some("Sender".into()), std::process::id(), Rc::new(|_| {}), None);
        let env = test_env(&[("HOME", &root_s), ("XDG_RUNTIME_DIR", &runtime), ("CLAUDE_CONFIG_DIR", &claude)]);
        let sender = Bridge::with_env(&sender_id, &claude, &sender_state, "", Rc::new(sender_host), env).unwrap();
        sender.start(&sender_socks, &root_s, None).await.unwrap();
        let msg = Units::from("hello pi");
        // The send ends with the write into the socket. It does not wait for Pi.
        sender.send_message(PI_ID, Some(&msg), false).await.unwrap();
        let deliver = pipe.wait_find(10_000, |v| v.get("t") == Some(&json!("deliver")));
        assert_eq!(deliver["kind"], "peer");
        let txt = deliver["text"].as_str().unwrap();
        assert!(txt.contains("Peer message from"), "expected framed peer message: {txt}");
        assert!(txt.ends_with("\nhello pi"), "expected message body: {txt}");
        let deliver_id = deliver["id"].as_str().unwrap().to_owned();
        writeln!(stdin, "{}", json!({ "t": "delivered", "id": deliver_id })).unwrap();
        stdin.flush().unwrap();
        sender.close().await.unwrap();
    });

    writeln!(stdin, "{}", json!({ "t": "shutdown" })).unwrap();
    stdin.flush().unwrap();
    let status = wait_child_exit(&mut sidecar, 10_000);
    assert_eq!(status.code(), Some(0));
    let _ = pipe.finish();
    assert!(!Path::new(&reg_path).exists());
    assert!(!Path::new(&key_path).exists());
    assert!(!Path::new(&sock_path).exists());

    // 2. Orphan test (`pi.test.ts:351`): kill stand-in parent with SIGKILL; sidecar sees EOF, unregisters, exits.
    let mut parent = Command::new(&exe)
        .args(["--fake-pi-parent", &exe, &host_js, PI_ID_2, &root_s])
        .env("HOME", &root_s)
        .env("XDG_RUNTIME_DIR", &runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn fake parent");
    let p_pipe = LinePipe::attach(parent.stdout.take().unwrap());
    let child_msg = p_pipe.wait_find(10_000, |v| v.get("t") == Some(&json!("child")));
    let orphan_pid = child_msg["pid"].as_u64().unwrap() as u32;
    let st_msg =
        p_pipe.wait_find(15_000, |v| v.get("t") == Some(&json!("status")) && v.get("receiver") == Some(&json!(true)));
    assert_eq!(st_msg["receiver"], true);
    assert_eq!(registry_jsons(&claude), vec![format!("{orphan_pid}.json")]);

    send_signal(parent.id(), libc::SIGKILL);
    let _ = parent.wait();
    let _ = p_pipe.finish();

    let dead = wait_until_sync(15_000, || !pid_alive(orphan_pid));
    if !dead {
        send_signal(orphan_pid, libc::SIGKILL);
        panic!("orphan sidecar {orphan_pid} stayed alive after parent SIGKILL");
    }
    assert!(wait_until_sync(5_000, || registry_jsons(&claude).is_empty()));
}

/// A call that the helper reads directly before the end of Pi still sends its message. With the stop in the same read it does not.
#[cfg(unix)]
fn test_a_message_directly_before_the_end_of_pi_goes_out() {
    use std::os::unix::fs::PermissionsExt as _;
    const PEER_ID: &str = "019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5f";
    let exe = path_str(own_program().expect("own_program"));
    let root = temp_dir("asb-pi-end-");
    let root_s = path_str(root.path());
    let claude = join(&[&root_s, "claude"]);
    let runtime = join(&[&root_s, "run"]);
    for dir in [&join(&[&claude, "sessions"]), &runtime] {
        make_dir(dir);
    }
    let host_js = join(&[&root_s, "host.js"]);
    let sock = join(&[&root_s, "peer.sock"]);
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();
    write_fake_peer_row(&claude, std::process::id(), "alpha", PEER_ID, "cli", &sock, &root_s);
    let (seen, frames) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for connection in listener.incoming() {
            let mut line = String::new();
            let _ = io::BufReader::new(connection.unwrap()).read_line(&mut line);
            let _ = seen.send(line);
        }
    });

    let status = json!({ "t": "call", "id": "status", "tool": "status" });
    let send = json!({ "t": "call", "id": "last", "tool": "send_message", "args": { "sessionId": PEER_ID, "text": "the last words" } });
    let calls_before = format!("{status}\n").repeat(70);
    for (what, last_input, is_sent) in [
        ("plain", format!("{send}\n"), true),
        ("behind 70 calls", format!("{calls_before}{send}\n"), true),
        ("the stop in the same read", format!("{send}\n{}\n", json!({ "t": "shutdown" })), false),
        ("no line end", send.to_string(), false),
    ] {
        let mut child = Command::new(&exe)
            .arg(&host_js)
            .env("HOME", &root_s)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", join(&[&root_s, "state"]))
            .env("CLAUDE_CONFIG_DIR", &claude)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sidecar");
        let mut stdin = child.stdin.take().unwrap();
        let pipe = LinePipe::attach(child.stdout.take().unwrap());
        writeln!(stdin, "{}", json!({ "t": "hello", "sessionId": PI_ID, "cwd": root_s, "title": "End", "pid": 1 }))
            .unwrap();
        pipe.wait_find(15_000, |v| v["t"] == "status" && v["receiver"] == true);
        // The helper stands still, so the input and its end are in the pipe before the next read.
        send_signal(child.id(), libc::SIGSTOP);
        stdin.write_all(last_input.as_bytes()).unwrap();
        drop(stdin);
        send_signal(child.id(), libc::SIGCONT);
        assert_eq!(wait_child_exit(&mut child, 10_000).code(), Some(0), "{what}");
        let lines: Vec<Value> = pipe.finish().iter().map(|line| serde_json::from_str(line).unwrap()).collect();
        let result = lines.iter().find(|line| line["id"] == "last").unwrap_or_else(|| panic!("{what}: no result"));
        assert_eq!(result["ok"], is_sent, "{what}: {result}");
        let frame = frames.recv_timeout(Duration::from_millis(if is_sent { 5_000 } else { 200 }));
        assert_eq!(frame.is_ok_and(|frame| frame.contains("the last words")), is_sent, "{what}");
    }
}

#[cfg(unix)]
fn test_pi_sidecar_signals_broken_stdout_and_deleted_cwd() {
    let exe = path_str(own_program().expect("own_program"));
    let root = temp_dir("asb-pi-sig-");
    let root_s = path_str(root.path());
    let claude = join(&[&root_s, "claude"]);
    let state = join(&[&root_s, "state"]);
    let runtime = join(&[&root_s, "run"]);
    let ext = join(&[&root_s, "ext"]);
    make_dir(&join(&[&claude, "sessions"]));
    make_dir(&state);
    make_dir(&runtime);
    make_dir(&ext);
    let host_js = join(&[&ext, "host.js"]);
    fs::write(&host_js, "// placeholder\n").unwrap();

    // SIGTERM and SIGINT each shut down cleanly with exit 0 and unregister.
    for (sig, sid) in [(libc::SIGTERM, PI_ID), (libc::SIGINT, PI_ID_2)] {
        let mut child = Command::new(&exe)
            .arg(&host_js)
            .env("HOME", &root_s)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", &state)
            .env("CLAUDE_CONFIG_DIR", &claude)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sidecar");
        let pid = child.id();
        let mut stdin = child.stdin.take().unwrap();
        let pipe = LinePipe::attach(child.stdout.take().unwrap());
        writeln!(stdin, "{}", json!({ "t": "hello", "sessionId": sid, "cwd": root_s, "title": "SigTest", "pid": 1 }))
            .unwrap();
        stdin.flush().unwrap();
        pipe.wait_find(15_000, |v| v.get("t") == Some(&json!("status")) && v.get("receiver") == Some(&json!(true)));
        assert_eq!(registry_jsons(&claude), vec![format!("{pid}.json")]);

        send_signal(pid, sig);
        let status = wait_child_exit(&mut child, 10_000);
        assert_eq!(status.code(), Some(0));
        drop(stdin);
        let _ = pipe.finish();
        assert!(registry_jsons(&claude).is_empty());
    }

    // Broken stdout pipe: close stdout reader, trigger a write via `call`, sidecar unregisters and exits 0.
    {
        let mut child = Command::new(&exe)
            .arg(&host_js)
            .env("HOME", &root_s)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", &state)
            .env("CLAUDE_CONFIG_DIR", &claude)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sidecar");
        let pid = child.id();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = io::BufReader::new(child.stdout.take().unwrap());
        writeln!(
            stdin,
            "{}",
            json!({ "t": "hello", "sessionId": PI_ID, "cwd": root_s, "title": "BrokenPipe", "pid": 1 })
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        line.clear();
        stdout.read_line(&mut line).unwrap();
        let st: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(st["receiver"], true);
        assert_eq!(registry_jsons(&claude), vec![format!("{pid}.json")]);

        // Close our read end of stdout so the sidecar's next write gets EPIPE.
        drop(stdout);
        for i in 0..4 {
            let _ = writeln!(stdin, "{}", json!({ "t": "call", "id": format!("bp-{i}"), "tool": "status" }));
            let _ = stdin.flush();
        }
        let status = wait_child_exit(&mut child, 10_000);
        assert_eq!(status.code(), Some(0));
        drop(stdin);
        assert!(registry_jsons(&claude).is_empty());
    }

    // Deleted start folder (D-40): succeeds with explicit absolute cwd; fails cleanly when cwd omitted.
    for (with_cwd, expect_ok) in [(true, true), (false, false)] {
        let gone = join(&[&root_s, if with_cwd { "gone-with-cwd" } else { "gone-no-cwd" }]);
        make_dir(&gone);
        let mut child = Command::new(&exe)
            .args(["--deleted-cwd-child", &gone, &host_js])
            .env("HOME", &root_s)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", &state)
            .env("CLAUDE_CONFIG_DIR", &claude)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn deleted-cwd child");
        let mut stdin = child.stdin.take().unwrap();
        let pipe = LinePipe::attach(child.stdout.take().unwrap());
        let mut hello_obj = serde_json::Map::new();
        hello_obj.insert("t".into(), json!("hello"));
        hello_obj.insert("sessionId".into(), json!(PI_ID));
        if with_cwd {
            hello_obj.insert("cwd".into(), json!(root_s));
        }
        hello_obj.insert("title".into(), json!("Gone"));
        hello_obj.insert("pid".into(), json!(1));
        writeln!(stdin, "{}", Value::Object(hello_obj)).unwrap();
        stdin.flush().unwrap();
        let st = pipe.wait_find(15_000, |v| v.get("t") == Some(&json!("status")));
        assert_eq!(st["receiver"], expect_ok, "with_cwd={with_cwd} got {st}");
        if !expect_ok {
            let reason = st["reason"].as_str().unwrap();
            assert!(reason.contains("ENOENT"), "expected ENOENT in reason: {reason}");
        }
        writeln!(stdin, "{}", json!({ "t": "shutdown" })).unwrap();
        stdin.flush().unwrap();
        let status = wait_child_exit(&mut child, 10_000);
        assert_eq!(status.code(), Some(0));
        let _ = pipe.finish();
        assert!(registry_jsons(&claude).is_empty());
    }
}

// ---------- Ignored tests (need Bun / Node and ASB_BASELINE) ----------

#[cfg(unix)]
fn require_baseline() -> PathBuf {
    let raw = std::env::var("ASB_BASELINE").expect("ASB_BASELINE must be set to the 1.26.0 baseline worktree");
    let path = PathBuf::from(&raw);
    assert!(path.join("bridge/dist/pi-host.js").is_file(), "missing bridge/dist/pi-host.js under ASB_BASELINE={raw}");
    assert!(path.join("bridge/dist/pi.js").is_file(), "missing bridge/dist/pi.js under ASB_BASELINE={raw}");
    path
}

#[cfg(unix)]
fn require_exe(name: &str) -> String {
    let env: Env = std::env::vars().collect();
    find_executable(name, Platform::CURRENT, &env)
        .unwrap_or_else(|e| panic!("find_executable({name}) failed: {e}"))
        .unwrap_or_else(|| panic!("required executable `{name}` was not found on PATH"))
}

#[cfg(unix)]
struct Rng(u64);

#[cfg(unix)]
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn usize(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
    fn bool(&mut self, num: usize, den: usize) -> bool {
        self.usize(den) < num
    }
}

#[cfg(unix)]
#[derive(Clone, Debug)]
enum PeerAction {
    Phone(String),
    Peer(String),
    ConnectorPrefix(String),
    ConnectorSuffix(String),
    ConnectorAsPeer(String),
}

#[cfg(unix)]
#[derive(Clone, Debug)]
enum AnswerAction {
    Delivered,
    DoubleDelivered,
    Refused(Option<Value>),
    DeliveredThenRefused,
    UnknownDeliveredThenReal,
    StatesDuringOpenThenDeliver,
    LateDeliveredAfterTimeout,
    LeaveOpen,
}

#[cfg(unix)]
#[derive(Clone, Debug)]
enum Step {
    /// Send raw bytes in one or more chunks (testing split lines, `\r\n`, bare `\r`, U+2028, broken JSON, etc.).
    RawChunks(Vec<Vec<u8>>),
    /// Send a JSON line and wait until stdout reaches at least `wait_lines` new lines (if `wait_lines > 0`).
    Line { raw: Vec<u8>, expect_lines: usize },
    /// Send a real message over the Unix socket to the sidecar, wait for `deliver`, and answer per `AnswerAction`.
    SocketDeliver { peer: PeerAction, answer: AnswerAction },
}

#[cfg(unix)]
#[derive(Clone, Debug)]
enum EndAction {
    ShutdownLine,
    Eof { trailing: Option<Vec<u8>> },
    SigTerm,
    SigInt,
}

#[cfg(unix)]
#[derive(Clone, Debug)]
struct Sequence {
    name: String,
    use_plugin_config: bool,
    session_id: String,
    steps: Vec<Step>,
    end: EndAction,
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct RunCapture {
    exit_code: Option<i32>,
    stdout: Vec<String>,
    registry: Option<Value>,
    registry_mode: Option<u32>,
    key_ok: Option<(bool, u32)>,
    cleaned_up: bool,
    db_runtime: Vec<Value>,
    db_receiver: Vec<Value>,
    db_messages: Vec<Value>,
}

#[cfg(unix)]
fn replace_dynamic(mut s: String, root: &str, pid: u32, sock: &str, uuids: &mut HashMap<String, String>) -> String {
    s = s.replace(root, "<ROOT>");
    if !sock.is_empty() {
        s = s.replace(sock, "<SOCK>");
    }
    let pid_str = pid.to_string();
    // Replace exact UUIDs (other than fixed test UUIDs) with deterministic <UUID_n> placeholders.
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 36 <= bytes.len()
            && bytes[i + 8] == b'-'
            && bytes[i + 13] == b'-'
            && bytes[i + 18] == b'-'
            && bytes[i + 23] == b'-'
            && s.is_char_boundary(i)
            && s.is_char_boundary(i + 36)
            && s[i..i + 36].bytes().enumerate().all(|(k, b)| matches!(k, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit())
        {
            let candidate = &s[i..i + 36];
            if candidate == PI_ID || candidate == PI_ID_2 {
                out.push_str(candidate);
            } else {
                let next_idx = uuids.len() + 1;
                let tag = uuids.entry(candidate.to_owned()).or_insert_with(|| format!("<UUID_{next_idx}>")).clone();
                out.push_str(&tag);
            }
            i += 36;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    // Replace `pid` only when surrounded by non-digits (so timestamps/numbers aren't mangled).
    if pid_str.len() >= 2 {
        let mut replaced = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(pos) = rest.find(&pid_str) {
            let before_ok = pos == 0 || !rest.as_bytes()[pos - 1].is_ascii_digit();
            let after_pos = pos + pid_str.len();
            let after_ok = after_pos == rest.len() || !rest.as_bytes()[after_pos].is_ascii_digit();
            if before_ok && after_ok {
                replaced.push_str(&rest[..pos]);
                replaced.push_str("<PID>");
                rest = &rest[after_pos..];
            } else {
                replaced.push_str(&rest[..after_pos]);
                rest = &rest[after_pos..];
            }
        }
        replaced.push_str(rest);
        out = replaced;
    }
    out
}

#[cfg(unix)]
fn normalize_json_value(v: &Value, root: &str, pid: u32, sock: &str, uuids: &mut HashMap<String, String>) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                let nv = match k.as_str() {
                    "pid" if val.is_number() => json!("<PID>"),
                    "startedAt" | "statusUpdatedAt" | "updatedAt" | "updated_at" | "createdAt" | "at"
                    | "lastSeenAt" | "registeredAt" | "sentAt" | "ts" => {
                        if val.is_number() {
                            json!("<TS>")
                        } else {
                            normalize_json_value(val, root, pid, sock, uuids)
                        }
                    }
                    "startTicks" | "procStart" if val.is_string() => json!("<TICKS>"),
                    "socket" | "messagingSocketPath" if val.is_string() => json!("<SOCK>"),
                    "peerToken" if val.is_string() => json!("<TOKEN>"),
                    "text" if val.is_string() => {
                        let raw = val.as_str().unwrap();
                        if let Ok(inner) = serde_json::from_str::<Value>(raw)
                            && (inner.is_object() || inner.is_array())
                        {
                            let norm_inner = normalize_json_value(&inner, root, pid, sock, uuids);
                            json!(serde_json::to_string(&norm_inner).unwrap())
                        } else {
                            json!(replace_dynamic(raw.to_owned(), root, pid, sock, uuids))
                        }
                    }
                    _ => normalize_json_value(val, root, pid, sock, uuids),
                };
                out.insert(k.clone(), nv);
            }
            Value::Object(out)
        }
        Value::Array(arr) => {
            Value::Array(arr.iter().map(|x| normalize_json_value(x, root, pid, sock, uuids)).collect())
        }
        Value::String(s) => json!(replace_dynamic(s.clone(), root, pid, sock, uuids)),
        _ => v.clone(),
    }
}

/// Waits until the newest message in the store of the helper has one of the `wanted` states.
#[cfg(unix)]
fn wait_message_status(db_path: &str, is_wanted: impl Fn(&str) -> bool, ctx: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    let conn = Connection::open(db_path).expect("open the store");
    loop {
        let status = conn.query_row("SELECT status FROM messages ORDER BY rowid DESC LIMIT 1", [], |row| row.get(0));
        let status: String = status.unwrap_or_default();
        if is_wanted(&status) {
            return;
        }
        assert!(Instant::now() < deadline, "the message stays {status:?} in {ctx}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
fn dump_sqlite_tables(
    db_path: &str,
    root: &str,
    pid: u32,
    sock: &str,
    uuids: &mut HashMap<String, String>,
) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    if !Path::new(db_path).exists() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let conn = Connection::open(db_path).expect("open bridge.db");
    let query_rows = |sql: &str, uuids: &mut HashMap<String, String>| -> Vec<Value> {
        let Ok(mut stmt) = conn.prepare(sql) else { return Vec::new() };
        let cols: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let rows = stmt
            .query_map([], |row| {
                let mut obj = serde_json::Map::new();
                for (idx, col) in cols.iter().enumerate() {
                    let v = match row.get_ref(idx)? {
                        rusqlite::types::ValueRef::Null => Value::Null,
                        rusqlite::types::ValueRef::Integer(i) => json!(i),
                        rusqlite::types::ValueRef::Real(f) => json!(f),
                        rusqlite::types::ValueRef::Text(b) => json!(String::from_utf8_lossy(b).into_owned()),
                        rusqlite::types::ValueRef::Blob(b) => json!(format!("<BLOB:{}>", b.len())),
                    };
                    obj.insert(col.clone(), v);
                }
                Ok(Value::Object(obj))
            })
            .ok();
        let mut out = Vec::new();
        if let Some(iter) = rows {
            for r in iter.flatten() {
                out.push(normalize_json_value(&r, root, pid, sock, uuids));
            }
        }
        out
    };
    let rt = query_rows("SELECT status, mode FROM runtime ORDER BY rowid", uuids);
    let rec = query_rows("SELECT singleton FROM receiver ORDER BY rowid", uuids);
    let msgs = query_rows(
        "SELECT id, peer_id, direction, text, status, turn_id, kind, drop_reason, status_reason, phone_input FROM messages ORDER BY rowid",
        uuids,
    );
    (rt, rec, msgs)
}

#[cfg(unix)]
fn replace_root_bytes(raw: &[u8], root_s: &str) -> Vec<u8> {
    let needle = b"<ROOT>";
    let repl = root_s.as_bytes();
    let mut out = Vec::with_capacity(raw.len() + 32);
    let mut i = 0;
    while i < raw.len() {
        if raw[i..].starts_with(needle) {
            out.extend_from_slice(repl);
            i += needle.len();
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    out
}
#[cfg(unix)]
fn run_sequence_against(program: &str, host_js_src: &Path, seq: &Sequence) -> RunCapture {
    use std::os::unix::fs::PermissionsExt as _;

    let ctx = format!("{}:{program}", seq.name);

    let root = temp_dir("asb-pi-cmp-");
    let root_s = path_str(root.path());
    let work_dir = join(&[&root_s, "work"]);
    let claude = join(&[&root_s, "claude"]);
    let state_base = join(&[&root_s, "state-home"]);
    let env_for_state = test_env(&[("HOME", &root_s), ("XDG_STATE_HOME", &state_base)]);
    let state_dir = if seq.use_plugin_config {
        join(&[&root_s, "plugin-state"])
    } else {
        pi_bridge_state_dir(&env_for_state, &root_s, Platform::CURRENT)
    };
    let db_path = join(&[&state_dir, &format!("{}.sqlite", seq.session_id)]);
    let runtime = join(&[&root_s, "run"]);
    let ext = join(&[&root_s, "ext"]);
    make_dir(&work_dir);
    make_dir(&join(&[&claude, "sessions"]));
    make_dir(&state_dir);
    make_dir(&runtime);
    make_dir(&ext);
    let host_js = join(&[&ext, "host.js"]);
    fs::copy(host_js_src, &host_js).expect("copy host.js");
    if seq.use_plugin_config {
        fs::write(
            join(&[&ext, "asb-bridge.json"]),
            serde_json::to_string(&json!({ "schema": 1, "claudeConfigDir": claude, "stateDir": state_dir })).unwrap(),
        )
        .unwrap();
    }

    // Pre-create listening sockets and peer registry rows if this sequence sends socket deliveries.
    let has_socket_deliver = seq.steps.iter().any(|s| matches!(s, Step::SocketDeliver { .. }));
    let phone_sock = join(&[&root_s, "phone.sock"]);
    let peer_sock = join(&[&root_s, "peer.sock"]);
    let phone_pid = std::process::id();
    let peer_pid = rustix::process::getppid().map_or(1, |p| p.as_raw_nonzero().get() as u32);
    let _sock_listeners: Vec<std::os::unix::net::UnixListener> = if has_socket_deliver {
        let l1 = std::os::unix::net::UnixListener::bind(&phone_sock).expect("bind phone.sock");
        let l2 = std::os::unix::net::UnixListener::bind(&peer_sock).expect("bind peer.sock");
        fs::set_permissions(&phone_sock, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&peer_sock, fs::Permissions::from_mode(0o600)).unwrap();
        write_fake_peer_row(
            &claude,
            phone_pid,
            "Phone",
            "00000000-0000-4000-8000-000000000001",
            "asb-relay",
            &phone_sock,
            &work_dir,
        );
        write_fake_peer_row(
            &claude,
            peer_pid,
            "peer-sender",
            "00000000-0000-4000-8000-000000000002",
            "claude",
            &peer_sock,
            &work_dir,
        );
        vec![l1, l2]
    } else {
        Vec::new()
    };

    let mut cmd = Command::new(program);
    cmd.arg(&host_js)
        .current_dir(&work_dir)
        .env("HOME", &root_s)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("XDG_STATE_HOME", &state_base)
        .env("CLAUDE_CONFIG_DIR", &claude)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {program}: {e}"));
    let pid = child.id();
    let mut stdin = child.stdin.take().unwrap();
    let pipe = LinePipe::attach(child.stdout.take().unwrap());

    let mut seen_lines = 0usize;
    let mut reg_snapshot: Option<Value> = None;
    let mut reg_mode: Option<u32> = None;
    let mut key_ok: Option<(bool, u32)> = None;
    let mut sock_path = String::new();
    let mut uuids = HashMap::new();

    let capture_live = |reg_snapshot: &mut Option<Value>,
                        reg_mode: &mut Option<u32>,
                        key_ok: &mut Option<(bool, u32)>,
                        sock_path: &mut String,
                        uuids: &mut HashMap<String, String>| {
        if reg_snapshot.is_some() {
            return;
        }
        let reg_file = join(&[&claude, "sessions", &format!("{pid}.json")]);
        if let Ok(raw) = fs::read_to_string(&reg_file)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
        {
            if let Some(s) = val.get("messagingSocketPath").and_then(Value::as_str) {
                *sock_path = s.to_owned();
            }
            *reg_mode = fs::metadata(&reg_file).ok().map(|m| m.permissions().mode() & 0o777);
            *reg_snapshot = Some(normalize_json_value(&val, &root_s, pid, sock_path, uuids));
            if !sock_path.is_empty() {
                let key_file = join(&[&claude, "sessions", &key_name(pid, sock_path)]);
                if let Ok(key_raw) = fs::read_to_string(&key_file)
                    && let Ok(key_val) = serde_json::from_str::<Value>(&key_raw)
                {
                    let km = fs::metadata(&key_file).map(|m| m.permissions().mode() & 0o777).unwrap_or(0);
                    let tok_ok = key_val
                        .get("peerToken")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()));
                    let start_ok = key_val.get("procStart").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
                    *key_ok = Some((tok_ok && start_ok, km));
                }
            }
        }
    };

    for (step_idx, step) in seq.steps.iter().enumerate() {
        match step {
            Step::RawChunks(chunks) => {
                for chunk in chunks {
                    let bytes = replace_root_bytes(chunk, &work_dir);
                    let _ = stdin.write_all(&bytes);
                    let _ = stdin.flush();
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            Step::Line { raw, expect_lines } => {
                let bytes = replace_root_bytes(raw, &work_dir);
                let _ = stdin.write_all(&bytes);
                let _ = stdin.flush();
                if *expect_lines > 0 {
                    seen_lines += *expect_lines;
                    let _ = pipe.wait_len(seen_lines, 15_000, &ctx);
                }
                if raw.windows(11).any(|w| w == b"\"t\":\"state\"") {
                    // The state goes into SQLite and the registry row before the row is read and before the next call.
                    std::thread::sleep(Duration::from_millis(25));
                }
                if *expect_lines > 0 {
                    capture_live(&mut reg_snapshot, &mut reg_mode, &mut key_ok, &mut sock_path, &mut uuids);
                }
            }
            Step::SocketDeliver { peer, answer } => {
                capture_live(&mut reg_snapshot, &mut reg_mode, &mut key_ok, &mut sock_path, &mut uuids);
                let target_id = seq.session_id.clone();
                let msg_id = format!("11111111-2222-4333-8444-{:012x}", step_idx + 1);
                run_local(async {
                    let list = peers(&claude).unwrap_or_default();
                    let target = list
                        .iter()
                        .find(|p| p.session_id == target_id)
                        .cloned()
                        .unwrap_or_else(|| panic!("target peer {target_id} not registered for {}", seq.name));
                    let phone_peer = list.iter().find(|p| p.pid == phone_pid).cloned().expect("phone relay peer row");
                    let frame = match peer {
                        PeerAction::Phone(txt) => {
                            phone_input_frame(&phone_peer, &target_id, &msg_id, &Units::from(txt.as_str()))
                        }
                        PeerAction::Peer(txt) => peer_frame_from(
                            &target_id,
                            &msg_id,
                            &peer_sock,
                            "peer-sender",
                            "00000000-0000-4000-8000-000000000002",
                            &Units::from(txt.as_str()),
                        ),
                        PeerAction::ConnectorPrefix(txt) => {
                            let body = format!("{CONNECTOR_PREFIX}\n{txt}");
                            phone_input_frame(&phone_peer, &target_id, &msg_id, &Units::from(body.as_str()))
                        }
                        PeerAction::ConnectorSuffix(txt) => {
                            let body = format!("{txt}\n{CONNECTOR_SUFFIX}");
                            phone_input_frame(&phone_peer, &target_id, &msg_id, &Units::from(body.as_str()))
                        }
                        PeerAction::ConnectorAsPeer(txt) => {
                            let body = format!("{CONNECTOR_PREFIX}\n{txt}");
                            peer_frame_from(
                                &target_id,
                                &msg_id,
                                &peer_sock,
                                "peer-sender",
                                "00000000-0000-4000-8000-000000000002",
                                &Units::from(body.as_str()),
                            )
                        }
                    };
                    let ok = send_frames(&claude, &target, &[frame], SendOptions::default()).await.unwrap();
                    assert!(ok, "send_frames failed for {}", seq.name);
                });
                seen_lines += 1;
                let lines = pipe.wait_len(seen_lines, 15_000, &ctx);
                let deliver: Value = serde_json::from_str(&lines[seen_lines - 1]).expect("deliver json");
                assert_eq!(deliver["t"], "deliver", "expected deliver in {}, got {deliver}", seq.name);
                let did = deliver["id"].as_str().unwrap().to_owned();
                let write_ans = |stdin: &mut std::process::ChildStdin, val: Value| {
                    writeln!(stdin, "{val}").unwrap();
                    stdin.flush().unwrap();
                };
                match answer {
                    AnswerAction::Delivered => {
                        write_ans(&mut stdin, json!({ "t": "delivered", "id": did }));
                    }
                    AnswerAction::DoubleDelivered => {
                        write_ans(&mut stdin, json!({ "t": "delivered", "id": did }));
                        write_ans(&mut stdin, json!({ "t": "delivered", "id": did }));
                    }
                    AnswerAction::Refused(reason) => {
                        let mut obj = serde_json::Map::new();
                        obj.insert("t".into(), json!("refused"));
                        obj.insert("id".into(), json!(did));
                        if let Some(r) = reason {
                            obj.insert("reason".into(), r.clone());
                        }
                        write_ans(&mut stdin, Value::Object(obj));
                    }
                    AnswerAction::DeliveredThenRefused => {
                        write_ans(&mut stdin, json!({ "t": "delivered", "id": did }));
                        write_ans(&mut stdin, json!({ "t": "refused", "id": did, "reason": "too late" }));
                    }
                    AnswerAction::UnknownDeliveredThenReal => {
                        write_ans(&mut stdin, json!({ "t": "delivered", "id": "unknown-id" }));
                        write_ans(&mut stdin, json!({ "t": "delivered", "id": did }));
                    }
                    AnswerAction::StatesDuringOpenThenDeliver => {
                        write_ans(&mut stdin, json!({ "t": "state", "state": "idle" }));
                        write_ans(&mut stdin, json!({ "t": "state", "state": "working" }));
                        std::thread::sleep(Duration::from_millis(40));
                        write_ans(&mut stdin, json!({ "t": "delivered", "id": did }));
                    }
                    AnswerAction::LateDeliveredAfterTimeout => {
                        // The helper gives up after 10 s.
                        wait_message_status(&db_path, |status| status == "unknown", &ctx);
                        write_ans(&mut stdin, json!({ "t": "delivered", "id": did }));
                    }
                    AnswerAction::LeaveOpen => {}
                }
                // The answer goes into the store before the next step or the shutdown.
                if !matches!(answer, AnswerAction::LeaveOpen) {
                    wait_message_status(&db_path, |status| !matches!(status, "" | "submitting"), &ctx);
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
        }
    }

    // Give any queued `state` update a moment to settle before ending.
    std::thread::sleep(Duration::from_millis(25));
    capture_live(&mut reg_snapshot, &mut reg_mode, &mut key_ok, &mut sock_path, &mut uuids);

    match &seq.end {
        EndAction::ShutdownLine => {
            let _ = stdin.write_all(b"{\"t\":\"shutdown\"}\n");
            let _ = stdin.flush();
        }
        EndAction::Eof { trailing } => {
            if let Some(tail) = trailing {
                let s = String::from_utf8_lossy(tail).replace("<ROOT>", &root_s);
                let _ = stdin.write_all(s.as_bytes());
                let _ = stdin.flush();
            }
            drop(stdin);
            let status = wait_child_exit(&mut child, 15_000);
            let raw_out = pipe.finish();
            return finalize_capture(
                &root_s,
                &claude,
                &state_dir,
                &seq.session_id,
                pid,
                &sock_path,
                status.code(),
                raw_out,
                reg_snapshot,
                reg_mode,
                key_ok,
                &mut uuids,
            );
        }
        EndAction::SigTerm => {
            if seen_lines == 0 {
                std::thread::sleep(Duration::from_millis(200));
            }
            send_signal(pid, libc::SIGTERM);
        }
        EndAction::SigInt => {
            if seen_lines == 0 {
                std::thread::sleep(Duration::from_millis(200));
            }
            send_signal(pid, libc::SIGINT);
        }
    }

    let status = wait_child_exit(&mut child, 15_000);
    drop(stdin);
    let raw_out = pipe.finish();
    finalize_capture(
        &root_s,
        &claude,
        &state_dir,
        &seq.session_id,
        pid,
        &sock_path,
        status.code(),
        raw_out,
        reg_snapshot,
        reg_mode,
        key_ok,
        &mut uuids,
    )
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn finalize_capture(
    root_s: &str,
    claude: &str,
    state_dir: &str,
    session_id: &str,
    pid: u32,
    sock_path: &str,
    exit_code: Option<i32>,
    raw_out: Vec<String>,
    registry: Option<Value>,
    registry_mode: Option<u32>,
    key_ok: Option<(bool, u32)>,
    uuids: &mut HashMap<String, String>,
) -> RunCapture {
    let stdout = raw_out
        .into_iter()
        .map(|line| {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                serde_json::to_string(&normalize_json_value(&v, root_s, pid, sock_path, uuids)).unwrap()
            } else {
                replace_dynamic(line, root_s, pid, sock_path, uuids)
            }
        })
        .collect();
    let reg_gone = !Path::new(&join(&[claude, "sessions", &format!("{pid}.json")])).exists();
    let key_gone = sock_path.is_empty() || !Path::new(&join(&[claude, "sessions", &key_name(pid, sock_path)])).exists();
    let sock_gone = sock_path.is_empty() || !Path::new(sock_path).exists();
    let db_path = join(&[state_dir, &format!("{session_id}.sqlite")]);
    let (db_runtime, db_receiver, db_messages) = dump_sqlite_tables(&db_path, root_s, pid, sock_path, uuids);
    RunCapture {
        exit_code,
        stdout,
        registry,
        registry_mode,
        key_ok,
        cleaned_up: reg_gone && key_gone && sock_gone,
        db_runtime,
        db_receiver,
        db_messages,
    }
}

#[cfg(unix)]
fn build_320_sequences(seed: u64) -> Vec<Sequence> {
    let mut seqs = Vec::with_capacity(320);
    let hello_ok = |sid: &str, title: Option<&str>, cwd: Option<&str>, eol: &str| -> Vec<u8> {
        let mut obj = serde_json::Map::new();
        obj.insert("t".into(), json!("hello"));
        obj.insert("sessionId".into(), json!(sid));
        if let Some(t) = title {
            obj.insert("title".into(), json!(t));
        }
        if let Some(c) = cwd {
            obj.insert("cwd".into(), json!(c));
        }
        obj.insert("pid".into(), json!(1));
        format!("{}{eol}", Value::Object(obj)).into_bytes()
    };

    // 20 targeted hand-crafted edge cases first.
    // 0: invalid UUID + call + duplicate valid hello (ignored!)
    seqs.push(Sequence {
        name: "edge-00-bad-uuid-dup-hello".into(),
        use_plugin_config: false,
        session_id: "not-a-uuid".into(),
        steps: vec![
            Step::Line { raw: b"{\"t\":\"hello\",\"sessionId\":\"not-a-uuid\",\"pid\":1}\n".to_vec(), expect_lines: 2 },
            Step::Line { raw: hello_ok(PI_ID, Some("Second"), Some("<ROOT>"), "\n"), expect_lines: 0 },
            Step::Line { raw: b"{\"t\":\"call\",\"id\":\"1\",\"tool\":\"status\"}\n".to_vec(), expect_lines: 1 },
        ],
        end: EndAction::ShutdownLine,
    });
    // 1: array sessionId coerced via JS String(["<uuid>"]) === "<uuid>"
    seqs.push(Sequence {
        name: "edge-01-array-session-id".into(),
        use_plugin_config: true,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line {
                raw: format!(
                    "{{\"t\":\"hello\",\"sessionId\":[\"{PI_ID}\"],\"cwd\":\"<ROOT>\",\"title\":123,\"pid\":1}}\n"
                )
                .into_bytes(),
                expect_lines: 2,
            },
            Step::Line {
                raw: b"{\"t\":\"call\",\"id\":42,\"tool\":\"status\",\"args\":null}\n".to_vec(),
                expect_lines: 1,
            },
        ],
        end: EndAction::ShutdownLine,
    });
    // 2: calls before hello, no hello at all, then EOF
    seqs.push(Sequence {
        name: "edge-02-no-hello-calls".into(),
        use_plugin_config: false,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line {
                raw: b"not json\n[1,2]\n{\"x\":1}\n{\"t\":99}\n{\"t\":\"unknown\"}\n".to_vec(),
                expect_lines: 0,
            },
            Step::Line { raw: b"{\"t\":\"call\",\"id\":\"a\",\"tool\":\"status\"}\n".to_vec(), expect_lines: 1 },
            Step::Line { raw: b"{\"t\":\"call\"}\n".to_vec(), expect_lines: 1 },
        ],
        end: EndAction::Eof { trailing: None },
    });
    // 3: CRLF, bare CR, U+2028, U+2029, split UTF-8 and split CRLF chunks
    seqs.push(Sequence {
        name: "edge-03-line-endings-and-splits".into(),
        use_plugin_config: true,
        session_id: PI_ID.into(),
        steps: vec![
            Step::RawChunks(vec![
                b"junk\r{\"t\":\"he".to_vec(),
                format!("llo\",\"sessionId\":\"{PI_ID}\",\"cwd\":\"<ROOT>\",\"title\":\"\u{1f600}\"")
                    .into_bytes(),
                b"}\r".to_vec(),
                b"\n".to_vec(),
            ]),
            Step::Line {
                raw: "{\"t\":\"call\",\"id\":\"u1\",\"tool\":\"status\"}\u{2028}{\"t\":\"call\",\"id\":\"u2\",\"tool\":\"nope\"}\u{2029}"
                    .as_bytes()
                    .to_vec(),
                expect_lines: 4, // ready + status + u1 + u2
            },
        ],
        end: EndAction::ShutdownLine,
    });
    // A call in the lines after the shutdown, with and without a receiver.
    for (name, session_id) in [("edge-03-call-after-shutdown", PI_ID), ("edge-03-call-after-shutdown-bad-uuid", "no")] {
        let hello = format!("{{\"t\":\"hello\",\"sessionId\":\"{session_id}\",\"cwd\":\"<ROOT>\",\"pid\":1}}\n");
        seqs.push(Sequence {
            name: name.into(),
            use_plugin_config: true,
            session_id: session_id.into(),
            steps: vec![
                Step::Line { raw: hello.into_bytes(), expect_lines: 2 },
                Step::Line {
                    raw: b"{\"t\":\"shutdown\"}\n{\"t\":\"call\",\"id\":\"late\",\"tool\":\"status\"}\n".to_vec(),
                    expect_lines: 1,
                },
            ],
            end: EndAction::Eof { trailing: None },
        });
    }
    // 4: trailing line without newline at EOF (valid hello with bad uuid -> still emits ready + status before exit)
    seqs.push(Sequence {
        name: "edge-04-trailing-no-eol".into(),
        use_plugin_config: false,
        session_id: "bad".into(),
        steps: vec![],
        end: EndAction::Eof { trailing: Some(b"{\"t\":\"hello\",\"sessionId\":\"bad\",\"pid\":1}".to_vec()) },
    });
    // 5: state sent in same burst right after hello (applied after start in order), then status call
    seqs.push(Sequence {
        name: "edge-05-queued-state-and-call".into(),
        use_plugin_config: true,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line {
                raw: format!(
                    "{{\"t\":\"hello\",\"sessionId\":\"{PI_ID}\",\"cwd\":\"<ROOT>\",\"title\":\"Burst\",\"pid\":1}}\n\
                     {{\"t\":\"state\",\"state\":\"working\"}}\n\
                     {{\"t\":\"state\",\"state\":\"invalid\"}}\n"
                )
                .into_bytes(),
                expect_lines: 2,
            },
            Step::Line { raw: b"{\"t\":\"state\",\"state\":\"working\"}\n".to_vec(), expect_lines: 0 },
            Step::Line { raw: b"{\"t\":\"call\",\"id\":\"s1\",\"tool\":\"status\"}\n".to_vec(), expect_lines: 1 },
        ],
        end: EndAction::ShutdownLine,
    });
    // 6: lone surrogates in title, call id, tool, refused reason
    seqs.push(Sequence {
        name: "edge-06-lone-surrogates".into(),
        use_plugin_config: false,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line {
                raw: format!(
                    "{{\"t\":\"hello\",\"sessionId\":\"{PI_ID}\",\"cwd\":\"<ROOT>\",\"title\":\"a\\ud800b\",\"pid\":1}}\n"
                )
                .into_bytes(),
                expect_lines: 2,
            },
            Step::Line {
                raw: b"{\"t\":\"call\",\"id\":\"id\\udc00\",\"tool\":\"bad\\ud800\"}\n".to_vec(),
                expect_lines: 1,
            },
            Step::SocketDeliver {
                peer: PeerAction::Phone("hi from phone".into()),
                answer: AnswerAction::Refused(Some(json!("")) ),
            },
        ],
        end: EndAction::ShutdownLine,
    });
    // 7: all 5 delivery kinds + refused edge values (missing reason, empty reason, 0, false, number)
    seqs.push(Sequence {
        name: "edge-07-all-delivery-kinds-and-refusals".into(),
        use_plugin_config: true,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line { raw: hello_ok(PI_ID, Some("Kinds"), Some("<ROOT>"), "\n"), expect_lines: 2 },
            Step::SocketDeliver { peer: PeerAction::Phone("plain phone".into()), answer: AnswerAction::Delivered },
            Step::Line { raw: b"{\"t\":\"state\",\"state\":\"working\"}\n".to_vec(), expect_lines: 0 },
            Step::SocketDeliver {
                peer: PeerAction::Phone("steer phone".into()),
                answer: AnswerAction::DoubleDelivered,
            },
            Step::SocketDeliver {
                peer: PeerAction::Peer("peer text".into()),
                answer: AnswerAction::DeliveredThenRefused,
            },
            Step::SocketDeliver {
                peer: PeerAction::ConnectorPrefix("conn pre".into()),
                answer: AnswerAction::UnknownDeliveredThenReal,
            },
            Step::SocketDeliver {
                peer: PeerAction::ConnectorSuffix("conn suf".into()),
                answer: AnswerAction::Refused(Some(json!("busy right now"))),
            },
            Step::SocketDeliver {
                peer: PeerAction::ConnectorAsPeer("conn peer".into()),
                answer: AnswerAction::Refused(None),
            },
            Step::SocketDeliver {
                peer: PeerAction::Phone("refuse-zero".into()),
                answer: AnswerAction::Refused(Some(json!(0))),
            },
            Step::SocketDeliver {
                peer: PeerAction::Phone("refuse-num".into()),
                answer: AnswerAction::Refused(Some(json!(404))),
            },
        ],
        end: EndAction::ShutdownLine,
    });
    // 8: shutdown while delivery is open (unanswered)
    seqs.push(Sequence {
        name: "edge-08-shutdown-during-open-delivery".into(),
        use_plugin_config: false,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line { raw: hello_ok(PI_ID, Some("OpenDel"), Some("<ROOT>"), "\n"), expect_lines: 2 },
            Step::SocketDeliver { peer: PeerAction::Phone("held".into()), answer: AnswerAction::LeaveOpen },
        ],
        end: EndAction::ShutdownLine,
    });
    // 9: SIGTERM while delivery is open
    seqs.push(Sequence {
        name: "edge-09-sigterm-during-open-delivery".into(),
        use_plugin_config: true,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line { raw: hello_ok(PI_ID, Some("SigOpen"), Some("<ROOT>"), "\n"), expect_lines: 2 },
            Step::SocketDeliver { peer: PeerAction::Peer("held-peer".into()), answer: AnswerAction::LeaveOpen },
        ],
        end: EndAction::SigTerm,
    });
    // 10: SIGINT after working + idle
    seqs.push(Sequence {
        name: "edge-10-sigint-idle".into(),
        use_plugin_config: false,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line { raw: hello_ok(PI_ID, None, None, "\n"), expect_lines: 2 },
            Step::Line {
                raw: b"{\"t\":\"state\",\"state\":\"working\"}\n{\"t\":\"state\",\"state\":\"idle\"}\n".to_vec(),
                expect_lines: 0,
            },
            Step::Line {
                raw: b"{\"t\":\"call\",\"id\":\"ls\",\"tool\":\"list_sessions\",\"args\":{}}\n".to_vec(),
                expect_lines: 1,
            },
        ],
        end: EndAction::SigInt,
    });
    // 11: bad tool args (zod errors for list_sessions and send_message)
    seqs.push(Sequence {
        name: "edge-11-zod-errors".into(),
        use_plugin_config: true,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line { raw: hello_ok(PI_ID, Some("Zod"), Some("<ROOT>"), "\n"), expect_lines: 2 },
            Step::Line { raw: b"{\"t\":\"call\",\"id\":\"z1\",\"tool\":\"list_sessions\",\"args\":\"bad\"}\n".to_vec(), expect_lines: 1 },
            Step::Line { raw: b"{\"t\":\"call\",\"id\":\"z2\",\"tool\":\"list_sessions\",\"args\":{\"nameContains\":7}}\n".to_vec(), expect_lines: 1 },
            Step::Line { raw: b"{\"t\":\"call\",\"id\":\"z3\",\"tool\":\"send_message\",\"args\":{}}\n".to_vec(), expect_lines: 1 },
            Step::Line { raw: b"{\"t\":\"call\",\"id\":\"z4\",\"tool\":\"send_message\",\"args\":{\"sessionId\":\"x\",\"text\":\"\"}}\n".to_vec(), expect_lines: 1 },
            Step::Line { raw: b"{\"t\":\"call\",\"id\":\"z5\",\"tool\":\"send_message\",\"args\":\"not-obj\"}\n".to_vec(), expect_lines: 1 },
        ],
        end: EndAction::ShutdownLine,
    });
    // 12: states sent during an open delivery (idle -> working), then a phone delivery must be steered
    seqs.push(Sequence {
        name: "edge-12-states-during-open-delivery".into(),
        use_plugin_config: false,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line { raw: hello_ok(PI_ID, Some("OpenState"), Some("<ROOT>"), "\n"), expect_lines: 2 },
            Step::SocketDeliver {
                peer: PeerAction::Phone("first-open".into()),
                answer: AnswerAction::StatesDuringOpenThenDeliver,
            },
            Step::SocketDeliver { peer: PeerAction::Phone("second-steered".into()), answer: AnswerAction::Delivered },
            Step::Line {
                raw: b"{\"t\":\"call\",\"id\":\"st12\",\"tool\":\"status\",\"args\":{}}\n".to_vec(),
                expect_lines: 1,
            },
        ],
        end: EndAction::ShutdownLine,
    });
    // 13: real 10 s timeout followed by a late `delivered` answer (records unknown, consumes late input)
    seqs.push(Sequence {
        name: "edge-13-late-answer-after-10s".into(),
        use_plugin_config: true,
        session_id: PI_ID.into(),
        steps: vec![
            Step::Line { raw: hello_ok(PI_ID, Some("Late10s"), Some("<ROOT>"), "\n"), expect_lines: 2 },
            Step::SocketDeliver {
                peer: PeerAction::Phone("late-msg".into()),
                answer: AnswerAction::LateDeliveredAfterTimeout,
            },
            Step::Line {
                raw: b"{\"t\":\"call\",\"id\":\"st13\",\"tool\":\"status\",\"args\":{}}\n".to_vec(),
                expect_lines: 1,
            },
        ],
        end: EndAction::ShutdownLine,
    });

    // Generate deterministic PRNG sequences up to 320 total.
    let mut rng = Rng(seed);
    let eols = ["\n", "\r\n", "\r", "\u{2028}", "\u{2029}"];
    let junk_lines = [
        "not json",
        "[1, 2, 3]",
        "null",
        "42",
        "\"str\"",
        "{\"x\":1}",
        "{\"t\":123}",
        "{\"t\":null}",
        "{\"t\":\"bogus\",\"v\":1}",
        "",
    ];
    let bad_sids = ["not-a-uuid", "", "12345", "../escape", "019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5g"];
    let titles = [Some("Alpha"), Some("Demo Pi"), Some("Line\tTab"), None];

    while seqs.len() < 320 {
        let idx = seqs.len();
        let use_plugin_config = rng.bool(1, 2);
        let good_hello = rng.bool(4, 5);
        let sid = if good_hello {
            if rng.bool(1, 2) { PI_ID.to_owned() } else { PI_ID_2.to_owned() }
        } else {
            bad_sids[rng.usize(bad_sids.len())].to_owned()
        };
        let mut steps = Vec::new();
        let eol = eols[rng.usize(eols.len())];

        // Optional leading junk or pre-hello state/call.
        if rng.bool(1, 3) {
            let j = junk_lines[rng.usize(junk_lines.len())];
            steps.push(Step::Line { raw: format!("{j}{eol}").into_bytes(), expect_lines: 0 });
        }
        if rng.bool(1, 6) {
            steps.push(Step::Line {
                raw: format!("{{\"t\":\"call\",\"id\":\"pre\",\"tool\":\"status\"}}{eol}").into_bytes(),
                expect_lines: 1,
            });
        }

        let skip_hello = rng.bool(1, 14);
        let registered = !skip_hello && good_hello;
        if !skip_hello {
            let title = titles[rng.usize(titles.len())];
            let cwd = if rng.bool(3, 4) { Some("<ROOT>") } else { None };
            let h = hello_ok(&sid, title, cwd, eol);
            if rng.bool(1, 4) && h.len() > 10 {
                let mid = 3 + rng.usize(h.len() - 6);
                steps.push(Step::RawChunks(vec![h[..mid].to_vec(), h[mid..].to_vec()]));
                // Synchronize on the 2 lines emitted by hello (ready + status) via a status call or wait.
                steps.push(Step::Line {
                    raw: format!("{{\"t\":\"call\",\"id\":\"sync\",\"tool\":\"status\"}}{eol}").into_bytes(),
                    expect_lines: 3,
                });
            } else {
                steps.push(Step::Line { raw: h, expect_lines: 2 });
            }
            if rng.bool(1, 5) {
                // Duplicate hello must be ignored.
                steps.push(Step::Line { raw: hello_ok(PI_ID, Some("Dup"), Some("<ROOT>"), eol), expect_lines: 0 });
            }
        }

        let op_count = 1 + rng.usize(5);
        for op in 0..op_count {
            let choice = rng.usize(7);
            match choice {
                0 => {
                    let j = junk_lines[rng.usize(junk_lines.len())];
                    steps.push(Step::Line { raw: format!("{j}{eol}").into_bytes(), expect_lines: 0 });
                }
                1 => {
                    let st = match rng.usize(3) {
                        0 => "working",
                        1 => "idle",
                        _ => "bogus",
                    };
                    steps.push(Step::Line {
                        raw: format!("{{\"t\":\"state\",\"state\":\"{st}\"}}{eol}").into_bytes(),
                        expect_lines: 0,
                    });
                }
                2 => {
                    let call_id = format!("c-{idx}-{op}");
                    let raw = match rng.usize(6) {
                        0 => format!("{{\"t\":\"call\",\"id\":\"{call_id}\",\"tool\":\"status\",\"args\":{{}}}}{eol}"),
                        1 => format!(
                            "{{\"t\":\"call\",\"id\":\"{call_id}\",\"tool\":\"list_sessions\",\"args\":{{}}}}{eol}"
                        ),
                        2 => format!(
                            "{{\"t\":\"call\",\"id\":\"{call_id}\",\"tool\":\"list_sessions\",\"args\":{{\"nameContains\":\"pi\"}}}}{eol}"
                        ),
                        3 => format!(
                            "{{\"t\":\"call\",\"id\":\"{call_id}\",\"tool\":\"send_message\",\"args\":{{}}}}{eol}"
                        ),
                        4 => format!(
                            "{{\"t\":\"call\",\"id\":\"{call_id}\",\"tool\":\"unknown_tool\",\"args\":null}}{eol}"
                        ),
                        _ => format!("{{\"t\":\"call\",\"id\":{op},\"tool\":\"status\"}}{eol}"),
                    };
                    steps.push(Step::Line { raw: raw.into_bytes(), expect_lines: 1 });
                }
                3 | 4 if registered => {
                    let msg = format!("body-{idx}-{op}");
                    let peer = match rng.usize(5) {
                        0 => PeerAction::Phone(msg),
                        1 => PeerAction::Peer(msg),
                        2 => PeerAction::ConnectorPrefix(msg),
                        3 => PeerAction::ConnectorSuffix(msg),
                        _ => PeerAction::ConnectorAsPeer(msg),
                    };
                    let answer = match rng.usize(9) {
                        0 => AnswerAction::Delivered,
                        1 => AnswerAction::DoubleDelivered,
                        2 => AnswerAction::Refused(Some(json!("nope"))),
                        3 => AnswerAction::Refused(Some(json!(""))),
                        4 => AnswerAction::Refused(None),
                        5 => AnswerAction::Refused(Some(json!(0))),
                        6 => AnswerAction::Refused(Some(json!(123))),
                        7 => AnswerAction::StatesDuringOpenThenDeliver,
                        _ => AnswerAction::DeliveredThenRefused,
                    };
                    steps.push(Step::SocketDeliver { peer, answer });
                }
                5 => {
                    // Stray delivered / refused for nonexistent IDs.
                    let raw = if rng.bool(1, 2) {
                        format!("{{\"t\":\"delivered\",\"id\":\"ghost-{op}\"}}{eol}")
                    } else {
                        format!("{{\"t\":\"refused\",\"id\":\"ghost-{op}\",\"reason\":\"r\"}}{eol}")
                    };
                    steps.push(Step::Line { raw: raw.into_bytes(), expect_lines: 0 });
                }
                _ => {
                    let call_id = format!("st-{idx}-{op}");
                    steps.push(Step::Line {
                        raw: format!("{{\"t\":\"call\",\"id\":\"{call_id}\",\"tool\":\"status\"}}{eol}").into_bytes(),
                        expect_lines: 1,
                    });
                }
            }
        }

        let end = match rng.usize(6) {
            0..=2 => EndAction::ShutdownLine,
            3 => EndAction::Eof { trailing: None },
            4 => EndAction::SigTerm,
            _ => EndAction::SigInt,
        };
        seqs.push(Sequence { name: format!("seq-{idx:03}"), use_plugin_config, session_id: sid, steps, end });
    }
    seqs
}

#[cfg(unix)]
fn test_pi_real_pipes_comparison_320_sequences() {
    let baseline = require_baseline();
    let bun = require_exe("bun");
    let rust_exe = path_str(own_program().expect("own_program"));
    let host_js_src = baseline.join("bridge/dist/pi-host.js");
    let seed = std::env::var("ASB_SEED").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0x5E_2026_0505);
    let seqs = build_320_sequences(seed);
    assert!(seqs.len() >= 300);

    let workers = 4usize;
    let next_idx = Arc::new(Mutex::new(0usize));
    let failures: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seqs = Arc::new(seqs);

    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let next_idx = Arc::clone(&next_idx);
        let failures = Arc::clone(&failures);
        let seqs = Arc::clone(&seqs);
        let bun = bun.clone();
        let rust_exe = rust_exe.clone();
        let host_js_src = host_js_src.clone();
        handles.push(std::thread::spawn(move || {
            loop {
                let idx = {
                    let mut g = next_idx.lock().unwrap();
                    if *g >= seqs.len() {
                        break;
                    }
                    let i = *g;
                    *g += 1;
                    i
                };
                let seq = &seqs[idx];
                let expected = run_sequence_against(&bun, &host_js_src, seq);
                let actual = run_sequence_against(&rust_exe, &host_js_src, seq);
                if expected != actual {
                    failures
                        .lock()
                        .unwrap()
                        .push(format!("MISMATCH in {} ({idx}):\n  BUN : {expected:#?}\n  RUST: {actual:#?}", seq.name));
                }
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let errs = failures.lock().unwrap();
    if !errs.is_empty() {
        for e in errs.iter().take(5) {
            eprintln!("{e}");
        }
        panic!("{} of {} pipe comparison sequences differed (seed={seed})", errs.len(), seqs.len());
    }
    // Also verify broken-stdout (EPIPE) parity between Bun and Rust: both exit 0 and remove registry + socket.
    let run_broken_stdout = |program: &str| -> (Option<i32>, bool) {
        let root = temp_dir("asb-pi-epipe-");
        let root_s = path_str(root.path());
        let claude = join(&[&root_s, "claude"]);
        let state = join(&[&root_s, "state"]);
        let runtime = join(&[&root_s, "run"]);
        let ext = join(&[&root_s, "ext"]);
        make_dir(&join(&[&claude, "sessions"]));
        make_dir(&state);
        make_dir(&runtime);
        make_dir(&ext);
        let host_js = join(&[&ext, "host.js"]);
        fs::copy(&host_js_src, &host_js).expect("copy host.js");
        let mut child = Command::new(program)
            .arg(&host_js)
            .env("HOME", &root_s)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", &state)
            .env("CLAUDE_CONFIG_DIR", &claude)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn epipe child");
        let pid = child.id();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = io::BufReader::new(child.stdout.take().unwrap());
        writeln!(stdin, "{}", json!({ "t": "hello", "sessionId": PI_ID, "cwd": root_s, "title": "Epipe", "pid": 1 }))
            .unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        line.clear();
        stdout.read_line(&mut line).unwrap();
        let st: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(st["receiver"], true);
        drop(stdout);
        for i in 0..4 {
            let _ = writeln!(stdin, "{}", json!({ "t": "call", "id": format!("e-{i}"), "tool": "status" }));
            let _ = stdin.flush();
        }
        let status = wait_child_exit(&mut child, 10_000);
        drop(stdin);
        let cleaned = !Path::new(&join(&[&claude, "sessions", &format!("{pid}.json")])).exists();
        (status.code(), cleaned)
    };
    assert_eq!(run_broken_stdout(&bun), (Some(0), true));
    assert_eq!(run_broken_stdout(&rust_exe), (Some(0), true));

    eprintln!(
        "pi_real_pipes_comparison: {} sequences + broken-stdout matched 1.26.0 (0 diffs, seed={seed})",
        seqs.len()
    );
}

#[cfg(unix)]
fn test_pi_real_extension_under_node_with_rust_helper() {
    let baseline = require_baseline();
    let node = require_exe("node");
    let rust_exe = path_str(own_program().expect("own_program"));
    let pi_js_src = baseline.join("bridge/dist/pi.js");

    let root = temp_dir("asb-pi-ext-node-");
    let root_s = path_str(root.path());
    let claude = join(&[&root_s, "claude"]);
    let state_home = join(&[&root_s, "state-home"]);
    let bridge_state = join(&[&root_s, "bridge-state"]);
    let runtime = join(&[&root_s, "run"]);
    let ext = join(&[&root_s, "ext"]);
    make_dir(&join(&[&claude, "sessions"]));
    make_dir(&state_home);
    make_dir(&bridge_state);
    make_dir(&runtime);
    make_dir(&ext);

    fs::copy(&pi_js_src, join(&[&ext, "index.js"])).expect("copy pi.js");
    fs::write(join(&[&ext, "host.js"]), "// rust helper entrypoint\n").unwrap();
    fs::write(join(&[&ext, "package.json"]), r#"{"name":"asb-bridge","version":"0.0.0","type":"module"}"#).unwrap();
    fs::write(
        join(&[&ext, "asb-bridge.json"]),
        serde_json::to_string(&json!({
            "schema": 1,
            "claudeConfigDir": claude,
            "stateDir": bridge_state,
            "bun": rust_exe,
        }))
        .unwrap(),
    )
    .unwrap();

    // Start a real peer receiver in this Rust process so Node's `list_sessions` and `send_message` hit it!
    let peer_id = random_uuid();
    let peer_state = join(&[&root_s, "peer-state"]);
    let peer_socks = join(&[&root_s, "peer-socks"]);
    make_dir(&peer_state);
    make_dir(&peer_socks);
    let peer_received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    // Write the Node.js driver script that loads the untouched 1.26.0 `bridge/dist/pi.js` with a fake Pi API.
    let driver = join(&[&root_s, "driver.mjs"]);
    let driver_code = format!(
        r#"import assert from 'node:assert/strict';
import {{ existsSync, readFileSync, readdirSync }} from 'node:fs';
import {{ join }} from 'node:path';
import {{ pathToFileURL }} from 'node:url';

const EXT_INDEX = {ext_index};
const RECORDS_DIR = {records_dir};
const SESSIONS_DIR = {sessions_dir};
const CWD = {cwd};
const ID1 = {id1};
const ID2 = {id2};
const PEER_ID = {peer_id};

const until = async (fn, label, ms = 15000) => {{
  const end = Date.now() + ms;
  while (Date.now() < end) {{
    const v = fn();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 25));
  }}
  throw new Error('timeout waiting for ' + label);
}};

const keepAlive = setInterval(() => {{}}, 1000);
try {{
const {{ default: extension }} = await import(pathToFileURL(EXT_INDEX).href);
assert.equal(typeof extension, 'function');

const handlers = new Map();
const tools = new Map();
const sent = [];
const pi = {{
  on(event, handler) {{ handlers.set(event, handler); }},
  registerTool(tool) {{ tools.set(String(tool.name), tool); }},
  sendUserMessage(text, options) {{ sent.push([text, options?.deliverAs]); }},
}};
extension(pi);
assert.deepEqual([...handlers.keys()].sort(), ['agent_settled', 'agent_start', 'session_shutdown', 'session_start']);
assert.deepEqual([...tools.keys()], ['list_sessions', 'send_message', 'status']);

// 1. Before session_start: status returns unavailable.
const before = await tools.get('status').execute('c0', {{}});
assert.equal(before.isError, true);
assert.equal(before.content[0].text, 'ASB Bridge is not available: The Pi session has not started.');

const ctx = (id, branch = []) => ({{
  cwd: CWD,
  sessionManager: {{
    getSessionId: () => id,
    getSessionFile: () => join(CWD, id + '.jsonl'),
    getSessionName: () => 'NodePiDemo',
    getBranch: () => branch,
  }},
}});
const readRec = (id) => JSON.parse(readFileSync(join(RECORDS_DIR, id + '.json'), 'utf8'));

// 2. Start session 1 -> Rust helper registers and updates record receiver=true.
await handlers.get('session_start')({{ reason: 'startup' }}, ctx(ID1));
await until(() => existsSync(join(RECORDS_DIR, ID1 + '.json')) && readRec(ID1).receiver === true, 'receiver true');

// 3. Tool calls: status, list_sessions, send_message to Rust peer.
const st = await tools.get('status').execute('c1', {{}});
assert.equal(st.isError, undefined);
const stBody = JSON.parse(st.content[0].text);
assert.equal(stBody.piSessionId, ID1);
assert.equal(stBody.registered, true);

const ls = await tools.get('list_sessions').execute('c2', {{}});
assert.equal(ls.isError, undefined);
const lsRows = JSON.parse(ls.content[0].text);
assert.ok(lsRows.some((r) => r.sessionId === PEER_ID), 'peer must appear in list_sessions');

const sm = await tools.get('send_message').execute('c3', {{ sessionId: PEER_ID, text: 'hello from node pi' }});
assert.equal(sm.isError, undefined);

// Signal Rust harness that session 1 is ready for inbound deliveries.
process.stdout.write(JSON.stringify({{ phase: 'ready1' }}) + '\n');

// 4. Wait for phone (steer), peer (followUp), and connector (followUp) deliveries from Rust harness.
await until(() => sent.length >= 3, '3 inbound deliveries');
assert.equal(sent[0][0], 'Phone hello to Pi');
assert.equal(sent[0][1], 'steer');
assert.ok(sent[1][0].includes('Peer message from') && sent[1][0].endsWith('\nPeer hello to Pi'));
assert.equal(sent[1][1], 'followUp');
assert.ok(sent[2][0].includes('Connector task to Pi'));
assert.equal(sent[2][1], 'followUp');

// 5. Turn lifecycle updates live record.
await handlers.get('agent_start')({{}}, ctx(ID1));
await until(() => readRec(ID1).state === 'working', 'working');
await handlers.get('agent_settled')({{ aborted: false }}, ctx(ID1, [{{ type: 'message', message: {{ role: 'assistant', stopReason: 'stop' }} }}]));
await until(() => readRec(ID1).state === 'idle' && readRec(ID1).lastOutcome === 'done', 'done');

// 6. Kill the Rust helper process: extension detects exit, sets receiver=false, tools return unavailable.
const helperFile = readdirSync(SESSIONS_DIR).find((f) => f.endsWith('.json') && JSON.parse(readFileSync(join(SESSIONS_DIR, f), 'utf8')).piSessionId === ID1);
assert.ok(helperFile, 'helper registry row');
const helperPid = JSON.parse(readFileSync(join(SESSIONS_DIR, helperFile), 'utf8')).pid;
process.kill(helperPid, 'SIGKILL');
await until(() => readRec(ID1).receiver === false, 'receiver false after SIGKILL');
const afterKill = await tools.get('status').execute('c4', {{}});
assert.equal(afterKill.isError, true);
assert.equal(afterKill.content[0].text, 'ASB Bridge is not available: The ASB Bridge sidecar stopped.');

// 7. Start session 2 -> new Rust helper registers, then session_shutdown removes live record and unregisters helper.
await handlers.get('session_start')({{ reason: 'new' }}, ctx(ID2));
await until(() => existsSync(join(RECORDS_DIR, ID2 + '.json')) && readRec(ID2).receiver === true, 'session 2 receiver true');
const helper2File = readdirSync(SESSIONS_DIR).find((f) => f.endsWith('.json') && JSON.parse(readFileSync(join(SESSIONS_DIR, f), 'utf8')).piSessionId === ID2);
assert.ok(helper2File, 'helper 2 registry row');
await handlers.get('session_shutdown')({{}}, ctx(ID2));
await until(() => !existsSync(join(RECORDS_DIR, ID2 + '.json')), 'record 2 removed');
await until(() => !existsSync(join(SESSIONS_DIR, helper2File)), 'helper 2 unregistered');
process.stdout.write(JSON.stringify({{ phase: 'done' }}) + '\n');
}} finally {{
  clearInterval(keepAlive);
}}
"#,
        ext_index = serde_json::to_string(&join(&[&ext, "index.js"])).unwrap(),
        records_dir = serde_json::to_string(&join(&[&state_home, "asb", "pi"])).unwrap(),
        sessions_dir = serde_json::to_string(&join(&[&claude, "sessions"])).unwrap(),
        cwd = serde_json::to_string(&root_s).unwrap(),
        id1 = serde_json::to_string(PI_ID).unwrap(),
        id2 = serde_json::to_string(PI_ID_2).unwrap(),
        peer_id = serde_json::to_string(&peer_id).unwrap(),
    );
    fs::write(&driver, driver_code).unwrap();

    run_local(async {
        let rx_log = Arc::clone(&peer_received);
        let peer_holder: Rc<std::cell::RefCell<Option<asb_bridge::pi_host::PiHostHandle>>> =
            Rc::new(std::cell::RefCell::new(None));
        let ph = Rc::clone(&peer_holder);
        let (peer_host, peer_handle) = create_pi_host(
            peer_id.clone(),
            Some("RustPeer".into()),
            std::process::id(),
            Rc::new(move |msg| {
                if let asb_bridge::pi_host::protocol::ToExtension::Deliver { id, text, .. } = msg {
                    rx_log.lock().unwrap().push(text.to_string_lossy());
                    if let Some(ref h) = *ph.borrow() {
                        h.answer_delivered(Some(&id.to_string_lossy()));
                    }
                }
            }),
            None,
        );
        peer_holder.replace(Some(peer_handle));
        let env = test_env(&[("HOME", &root_s), ("XDG_RUNTIME_DIR", &runtime), ("CLAUDE_CONFIG_DIR", &claude)]);
        let peer_bridge = Bridge::with_env(&peer_id, &claude, &peer_state, "", Rc::new(peer_host), env).unwrap();
        peer_bridge.start(&peer_socks, &root_s, None).await.unwrap();

        let mut node_child = Command::new(&node)
            .arg(&driver)
            .env("HOME", &root_s)
            .env("XDG_STATE_HOME", &state_home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("CLAUDE_CONFIG_DIR", &claude)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn node driver");
        let node_pipe = LinePipe::attach(node_child.stdout.take().unwrap());
        let mut node_err = node_child.stderr.take().unwrap();
        let err_thread = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = node_err.read_to_string(&mut s);
            s
        });

        // Wait for Node driver to reach phase=ready1 (meaning `status`, `list_sessions`, and `send_message` succeeded).
        let ready1 = tokio::task::spawn_blocking({
            let lines = Arc::clone(&node_pipe.lines);
            let eof = Arc::clone(&node_pipe.eof);
            move || {
                wait_until_sync(20_000, || {
                    lines.lock().unwrap().iter().any(|l| l.contains("\"ready1\"")) || *eof.lock().unwrap()
                });
                lines.lock().unwrap().iter().any(|l| l.contains("\"ready1\""))
            }
        })
        .await
        .unwrap();
        if !ready1 {
            let status = wait_child_exit(&mut node_child, 5_000);
            let stderr = err_thread.join().unwrap();
            panic!("node driver exited before ready1 (status={status:?}):\n{stderr}");
        }

        // Verify our Rust peer actually received `hello from node pi`!
        let got_peer = wait_until_sync(5_000, || !peer_received.lock().unwrap().is_empty());
        assert!(got_peer, "Rust peer did not receive message from Node pi.js");
        assert!(peer_received.lock().unwrap()[0].ends_with("\nhello from node pi"));

        // Register a live Phone relay row so `phone-input` frames are verified by Bridge.
        let phone_sock = join(&[&root_s, "node-phone.sock"]);
        let _phone_inbox = inbox(&root_s, |_| Ok(()), Some("node-phone.sock"), None).unwrap();
        let phone_pid = rustix::process::getppid().map_or(1, |p| p.as_raw_nonzero().get() as u32);
        write_fake_peer_row(
            &claude,
            phone_pid,
            "Phone",
            "00000000-0000-4000-8000-000000000001",
            "asb-relay",
            &phone_sock,
            &root_s,
        );

        // Send 1) phone, 2) peer, 3) connector deliveries to the Pi session.
        let all_peers = peers(&claude).unwrap();
        let target = all_peers.iter().find(|p| p.session_id == PI_ID).cloned().expect("pi receiver");
        let phone_peer = all_peers.iter().find(|p| p.pid == phone_pid).cloned().expect("phone relay");
        let f_phone = phone_input_frame(&phone_peer, PI_ID, &random_uuid(), &Units::from("Phone hello to Pi"));
        assert!(send_frames(&claude, &target, &[f_phone], SendOptions::default()).await.unwrap());

        let peer_msg = Units::from("Peer hello to Pi");
        peer_bridge.send_message(PI_ID, Some(&peer_msg), false).await.unwrap();

        let conn_body = format!("Connector task to Pi\n{CONNECTOR_SUFFIX}");
        assert!(conn_body.contains(CONNECTOR_LINE));
        let f_conn = phone_input_frame(&phone_peer, PI_ID, &random_uuid(), &Units::from(conn_body.as_str()));
        assert!(send_frames(&claude, &target, &[f_conn], SendOptions::default()).await.unwrap());

        // Wait for Node driver to complete all remaining phases (turn, SIGKILL, session 2, shutdown).
        let status = tokio::task::spawn_blocking(move || wait_child_exit(&mut node_child, 25_000)).await.unwrap();
        let out_lines = node_pipe.finish();
        let stderr = err_thread.join().unwrap();
        assert!(
            status.success() && out_lines.iter().any(|l| l.contains("\"done\"")),
            "node driver failed (status={status:?})\nstdout={out_lines:?}\nstderr:\n{stderr}"
        );

        peer_bridge.close().await.unwrap();
    });
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    #[cfg(unix)]
    if args.get(1).map(String::as_str) == Some("--fake-pi-parent") {
        start(Runtime::Bun);
        let code = run_fake_pi_parent(&args[1..]);
        finish();
        exit(code);
    }
    #[cfg(unix)]
    if args.get(1).map(String::as_str) == Some("--deleted-cwd-child") {
        start(Runtime::Bun);
        let code = run_deleted_cwd_child(&args[1..]);
        finish();
        exit(code);
    }
    if let Some(first) = args.get(1)
        && first.ends_with("host.js")
    {
        start(Runtime::Bun);
        exit(run_local(run_pi_cli(first)));
    }

    #[cfg(unix)]
    let tests: [(&str, bool, fn()); 5] = [
        (
            "pi_sidecar_register_deliver_call_shutdown_and_orphan",
            false,
            test_pi_sidecar_register_deliver_call_shutdown_and_orphan,
        ),
        (
            "a_message_directly_before_the_end_of_pi_goes_out",
            false,
            test_a_message_directly_before_the_end_of_pi_goes_out,
        ),
        (
            "pi_sidecar_signals_broken_stdout_and_deleted_cwd",
            false,
            test_pi_sidecar_signals_broken_stdout_and_deleted_cwd,
        ),
        ("pi_real_pipes_comparison_320_sequences", true, test_pi_real_pipes_comparison_320_sequences),
        ("pi_real_extension_under_node_with_rust_helper", true, test_pi_real_extension_under_node_with_rust_helper),
    ];
    #[cfg(not(unix))]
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
    finish();
}
