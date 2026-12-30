//! Real-process integration and Node.js extension tests for the Pi sidecar (`harness = false`).
//! Dispatches `<folder>/host.js`, `--fake-pi-parent`, and `--deleted-cwd-child` through `own_program()`
//! with no extra `[[bin]]` target or test-only flags in library code.

#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::fs;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use asb_bridge::app_host::{App, create_app_host, run_app_cli};
use asb_bridge::bridge::Bridge;
use asb_bridge::peer::{SendOptions, inbox, peers, phone_input_frame, send_frames};
use asb_bridge::platform::key_name;
use asb_core::js::Units;
use asb_core::limits::CONNECTOR_LINE;
use asb_core::path::join;
use asb_core::platform::{Env, Platform, Runtime};
use asb_core::platform_paths::find_executable;
use asb_core::process::random_uuid;
use asb_core::program::{exit, finish, own_program, start};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::task::LocalSet;

const PI_ID: &str = "019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5d";
const PI_ID_2: &str = "019b2c3d-4e5f-7a6b-8c7d-0e1f2a3b4c5e";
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

/// Helper that changes into `args[1]`, removes that directory, and runs `run_app_cli(&args[2])`.
#[cfg(unix)]
fn run_deleted_cwd_child(args: &[String]) -> i32 {
    let dir = args.get(1).expect("dir");
    let host_js = args.get(2).expect("host_js");
    std::env::set_current_dir(dir).expect("chdir");
    fs::remove_dir(dir).expect("rmdir");
    run_local(run_app_cli(host_js))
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

    // 1. Full sidecar lifecycle over real OS pipes.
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
    assert!(c3["text"].as_str().unwrap().contains("text: expected 1 or more characters"), "unexpected c3: {c3}");

    // Send a peer message from a real Bridge sender to the Pi sidecar over the Unix socket.
    run_local(async {
        let sender_id = random_uuid();
        let sender_state = join(&[&root_s, "sender-state"]);
        let sender_socks = join(&[&root_s, "sender-socks"]);
        make_dir(&sender_state);
        make_dir(&sender_socks);
        let (sender_host, _h) = create_app_host(
            App::Pi,
            sender_id.clone(),
            Some("Sender".into()),
            std::process::id(),
            Rc::new(|_| {}),
            None,
        );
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

    // 2. Orphan test: kill stand-in parent with SIGKILL; sidecar sees EOF, unregisters, exits.
    for (host_js, session_id) in [(host_js, PI_ID_2), (join(&[&ext, "opencode-host.js"]), "ses_asbTestOpenCode01")] {
        let mut parent = Command::new(&exe)
            .args(["--fake-pi-parent", &exe, &host_js, session_id, &root_s])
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
        let st_msg = p_pipe
            .wait_find(15_000, |v| v.get("t") == Some(&json!("status")) && v.get("receiver") == Some(&json!(true)));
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
        let sockets = asb_core::folder::read_dir_sorted(Path::new(&sock_path).parent().unwrap()).unwrap();
        assert!(sockets.is_empty(), "{sockets:?}");
    }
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

    // Deleted start folder: succeeds with explicit absolute cwd; fails cleanly when cwd omitted.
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
            assert!(reason.contains("getcwd"), "{reason}");
        }
        writeln!(stdin, "{}", json!({ "t": "shutdown" })).unwrap();
        stdin.flush().unwrap();
        let status = wait_child_exit(&mut child, 10_000);
        assert_eq!(status.code(), Some(0));
        let _ = pipe.finish();
        assert!(registry_jsons(&claude).is_empty());
    }
}

/// A real receiver in this process that keeps the text of each message.
#[cfg(unix)]
async fn start_peer(root: &str, id: &str, claude: &str, runtime: &str) -> (Bridge, Arc<Mutex<Vec<String>>>) {
    let state = join(&[root, "peer-state"]);
    let socks = join(&[root, "peer-socks"]);
    make_dir(&state);
    make_dir(&socks);
    let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&received);
    let holder: Rc<std::cell::RefCell<Option<asb_bridge::app_host::AppHostHandle>>> =
        Rc::new(std::cell::RefCell::new(None));
    let host_holder = Rc::clone(&holder);
    let (host, handle) = create_app_host(
        App::Pi,
        id.to_owned(),
        Some("RustPeer".into()),
        std::process::id(),
        Rc::new(move |msg| {
            if let asb_bridge::app_host::protocol::ToExtension::Deliver { id, text, .. } = msg {
                log.lock().unwrap().push(text.to_string_lossy());
                if let Some(ref h) = *host_holder.borrow() {
                    h.answer_delivered(Some(&id.to_string_lossy()), None);
                }
            }
        }),
        None,
    );
    holder.replace(Some(handle));
    let env = test_env(&[("HOME", root), ("XDG_RUNTIME_DIR", runtime), ("CLAUDE_CONFIG_DIR", claude)]);
    let bridge = Bridge::with_env(id, claude, &state, "", Rc::new(host), env).unwrap();
    bridge.start(&socks, root, None).await.unwrap();
    (bridge, received)
}

#[cfg(unix)]
fn test_pi_real_extension_under_node_with_rust_helper() {
    // The extension reads the start time of Pi in /proc, so on macOS it writes no live record.
    if !cfg!(target_os = "linux") {
        eprintln!("skipped: this system has no /proc");
        return;
    }
    let env: Env = std::env::vars().collect();
    let Some(node) = find_executable("node", Platform::CURRENT, &env).unwrap() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let rust_exe = path_str(own_program().expect("own_program"));
    let pi_js_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../bridge/dist/pi.js");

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

    // Write the Node.js driver script that loads the `bridge/dist/pi.js` with a fake Pi API.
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
        let (peer_bridge, peer_received) = start_peer(&root_s, &peer_id, &claude, &runtime).await;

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

/// The built OpenCode plugin under Bun, with a made-up OpenCode around it and the real helper.
#[cfg(unix)]
fn test_opencode_real_plugin_under_bun_with_rust_helper() {
    const SESSION: &str = "ses_asbTestOpenCode01";
    const BRIDGE_ID: &str = "18284f68-b2c6-5cca-8fb7-12d5973743f9";
    const DRIVER: &str = r#"
const [folder, cwd, peer, session] = process.argv.slice(2);
const { default: plugin } = await import(folder + '/index.js');
const tools = new Map();
let gotMessage;
const message = new Promise(done => { gotMessage = done; });
const row = { id: session, title: 'Demo', location: { directory: cwd }, time: { updated: Date.now() } };
const cleanup = await plugin.setup({
  app: { version: '2.4.0' }, location: { directory: cwd },
  session: { list: async () => [row], get: async () => row, context: async () => [{ id: 'msg_1', type: 'user' }],
    synthetic: async input => { gotMessage(input); return { id: 'msg_2' }; } },
  agent: { list: async () => [] },
  event: { subscribe: async function* () { await new Promise(() => {}); } },
  tool: { transform: change => change({ namespace() {}, add: tool => tools.set(tool.name, tool) }) },
});
const send = tools.get('send_message');
console.log(JSON.stringify({ sent: await send.execute({ sessionId: peer, text: 'hello from OpenCode' }, { sessionID: session }) }));
console.log(JSON.stringify({ got: await message }));
await cleanup();
process.exit(0);
"#;
    let env: Env = std::env::vars().collect();
    let Some(bun) = find_executable("bun", Platform::CURRENT, &env).unwrap() else {
        eprintln!("skipped: bun is not on PATH");
        return;
    };
    let root = temp_dir("asb-opencode-bun-");
    let root_s = path_str(root.path());
    let claude = join(&[&root_s, "claude"]);
    let runtime = join(&[&root_s, "run"]);
    let plugin = join(&[&root_s, "plugin"]);
    for dir in [&join(&[&claude, "sessions"]), &runtime, &plugin] {
        make_dir(dir);
    }
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../bridge/dist/opencode.js");
    fs::copy(built, join(&[&plugin, "index.js"])).unwrap();
    let settings = json!({
        "schema": 1,
        "claudeConfigDir": claude,
        "stateDir": join(&[&root_s, "state"]),
        "program": own_program().unwrap(),
    });
    fs::write(join(&[&plugin, "asb-bridge.json"]), settings.to_string()).unwrap();
    let driver = join(&[&root_s, "driver.mjs"]);
    fs::write(&driver, DRIVER).unwrap();

    run_local(async {
        let peer_id = random_uuid();
        let (peer, received) = start_peer(&root_s, &peer_id, &claude, &runtime).await;
        let own_row = registry_jsons(&claude);
        let mut child = Command::new(bun)
            .args([&driver, &plugin, &root_s, &peer_id, SESSION])
            .env("HOME", &root_s)
            .env("XDG_RUNTIME_DIR", &runtime)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = LinePipe::attach(child.stdout.take().unwrap());
        let line = async |index: usize| loop {
            if let Some(line) = out.lines.lock().unwrap().get(index) {
                break serde_json::from_str::<Value>(line).unwrap();
            }
            assert!(!*out.eof.lock().unwrap(), "the driver ended");
            tokio::time::sleep(Duration::from_millis(15)).await;
        };
        let sent = &line(0).await["sent"];
        assert!(sent["content"].is_string(), "{sent}");
        while received.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(received.lock().unwrap()[0].ends_with("\nhello from OpenCode"));

        peer.send_message(BRIDGE_ID, Some(&Units::from("hello OpenCode")), false).await.unwrap();
        let got = &line(1).await["got"];
        assert_eq!((&got["sessionID"], &got["delivery"]), (&json!(SESSION), &json!("steer")));
        assert!(got["text"].as_str().unwrap().ends_with("\nhello OpenCode"), "{got}");
        let status = tokio::task::spawn_blocking(move || wait_child_exit(&mut child, 15_000)).await.unwrap();
        assert!(status.success());
        assert_eq!(registry_jsons(&claude), own_row);
        peer.close().await.unwrap();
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
        exit(run_local(run_app_cli(first)));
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
        ("pi_real_extension_under_node_with_rust_helper", false, test_pi_real_extension_under_node_with_rust_helper),
        (
            "opencode_real_plugin_under_bun_with_rust_helper",
            false,
            test_opencode_real_plugin_under_bun_with_rust_helper,
        ),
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
