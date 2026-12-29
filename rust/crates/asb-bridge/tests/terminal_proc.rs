//! Real-process integration tests for `agy`, `mcode`, and `keeper` (`harness = false`).
//! Dispatches `agy.js`, `mcode.js`/`receiver.js` (including `--keep`), and `--fake-parent`
//! directly through `std::env::current_exe()` with no extra `[[bin]]` target or test-only flags in library code.

#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

use std::fs;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use asb_bridge::agy::{AgyBindConfig, AgyBinding, run_agy_cli, run_agy_server_io};
use asb_bridge::keeper::{KeeperFile, KeeperIdentity, mcode_state};
use asb_bridge::mcode::{McodeBindConfig, McodeBinding, run_mcode_cli, run_mcode_server_io};
use asb_bridge::mcp::{StdinReader, StdoutWriter};
use asb_bridge::peer::peers;
use asb_core::agy::mailbox::{StopHook, take_agy_mailbox};
use asb_core::agy::screen::session_start;
use asb_core::js::{self, Lossless};
use asb_core::mcode::live::{mcode_bridge_id, mcode_records_dir};
use asb_core::mcode::mailbox::take_mcode_mailbox;
use asb_core::path::join;
use asb_core::platform::{Env, Platform, Runtime};
use asb_core::process::random_uuid;
use asb_core::program::{exit, finish, own_program, start};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::task::LocalSet;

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

fn write_mode_0600(path: &str, body: &str) {
    fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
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

async fn wait_until(timeout_ms: u64, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("condition timed out after {timeout_ms} ms");
}

/// Fake parent process (`--fake-parent <kind> <program> <bundle_path> <work_dir>`).
/// Commands on stdin:
///   '+' -> spawn [program, bundle_path], initialize MCP, record child pid into `<work_dir>/child`
///   '-' -> close stdin of oldest child and reap it asynchronously
///   'k' -> SIGKILL oldest child and wait for it
fn run_fake_parent(args: &[String]) -> i32 {
    let program = args.get(1).expect("program");
    let bundle = args.get(2).expect("bundle");
    let work_dir = args.get(3).expect("work_dir");
    let mut children: Vec<Child> = Vec::new();
    let mut stdin = io::stdin().lock();
    let mut buf = [0u8; 64];
    loop {
        let n = match stdin.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &buf[..n] {
            match b {
                b'+' => {
                    let mut child = Command::new(program)
                        .arg(bundle)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::inherit())
                        .spawn()
                        .expect("spawn child");
                    let init = json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "initialize",
                        "params": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": {},
                            "clientInfo": { "name": "test", "version": "1" }
                        }
                    });
                    let mut child_in = child.stdin.take().unwrap();
                    writeln!(child_in, "{}", js::stringify(&init)).unwrap();
                    child_in.flush().unwrap();
                    let child_out = child.stdout.take().unwrap();
                    let mut reader = io::BufReader::new(child_out);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let reply: Value = serde_json::from_str(&line).expect("valid initialize json");
                    assert!(
                        reply.get("result").and_then(|r| r.get("serverInfo")).is_some(),
                        "initialize failed: {line}"
                    );
                    let pid = child.id();
                    fs::write(join(&[work_dir, "child"]), pid.to_string()).unwrap();
                    child.stdin = Some(child_in);
                    // Drain any further stdout in background so child never blocks on pipe.
                    std::thread::spawn(move || {
                        let mut sink = [0u8; 256];
                        while matches!(reader.read(&mut sink), Ok(k) if k > 0) {}
                    });
                    children.push(child);
                }
                b'-' if !children.is_empty() => {
                    let mut child = children.remove(0);
                    drop(child.stdin.take());
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
                b'k' if !children.is_empty() => {
                    let mut child = children.remove(0);
                    let _ = child.kill();
                    let _ = child.wait();
                }
                _ => {}
            }
        }
    }
    for mut child in children {
        let _ = child.kill();
        let _ = child.wait();
    }
    0
}

#[cfg(unix)]
fn test_mcode_handover_all_four_modes() {
    let exe = path_str(own_program().unwrap());
    let session = format!("mvs_{}", "a".repeat(32));
    let sender_session = format!("mvs_{}", "b".repeat(32));
    for end in ["parent", "bundle", "before-parent", "before-bundle"] {
        run_local(async {
            let root = temp_dir("asb-keeper-");
            let root_str = path_str(root.path());
            let config = join(&[&root_str, "config"]);
            let bundle = join(&[&root_str, "receiver.js"]);
            fs::write(&bundle, "// marker").unwrap();

            let env = test_env(&[
                ("HOME", &root_str),
                ("XDG_RUNTIME_DIR", &root_str),
                ("XDG_STATE_HOME", &root_str),
                ("CLAUDE_CONFIG_DIR", &config),
                ("ASB_MCODE_SESSION", &session),
            ]);
            let mut parent = Command::new(&exe)
                .args(["--fake-parent", "mcode", &exe, &bundle, &root_str])
                .current_dir(&root_str)
                .env_clear()
                .envs(&env)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn fake mcode parent");
            let parent_pid = parent.id();
            let parent_ticks = session_start(parent_pid, Platform::CURRENT).expect("parent ticks");
            let parent_id = KeeperIdentity {
                agy_pid: parent_pid,
                agy_start_ticks: parent_ticks.clone(),
                kitty_pid: None,
                kitty_window_id: None,
                kitty_listen_on: None,
            };
            let state = mcode_state(&env, &root_str, Platform::CURRENT);
            let claim_path = join(&[&state, &format!("keeper-{parent_pid}-{parent_ticks}.json")]);

            let mut sender_env = env.clone();
            sender_env.insert("ASB_MCODE_SESSION".into(), sender_session.clone());
            let mut sender_cfg = McodeBindConfig::new(
                Some(KeeperIdentity {
                    agy_pid: std::process::id(),
                    agy_start_ticks: "456".into(),
                    kitty_pid: None,
                    kitty_window_id: None,
                    kitty_listen_on: None,
                }),
                sender_env,
                root_str.clone(),
                Platform::CURRENT,
                None,
            );
            sender_cfg.kitty_delivery = false;
            sender_cfg.read = std::rc::Rc::new(|| Box::pin(async { Ok(Vec::new()) }));
            sender_cfg.start_of = std::rc::Rc::new(|_| Box::pin(async { Some("456".to_owned()) }));
            let sender = McodeBinding::new(sender_cfg).unwrap();

            let bridge_id = mcode_bridge_id(&session);
            let receiver = || {
                peers(&config)
                    .unwrap_or_default()
                    .into_iter()
                    .find(|row| row.entrypoint.as_deref() == Some("mcode-asb-bridge") && row.session_id == bridge_id)
            };
            let child_pid_file = join(&[&root_str, "child"]);
            let child_pid =
                || fs::read_to_string(&child_pid_file).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
            let mut parent_in = parent.stdin.take().unwrap();
            let mut send_cmd = |s: &str| {
                parent_in.write_all(s.as_bytes()).unwrap();
                parent_in.flush().unwrap();
            };

            send_cmd("+");
            wait_until(4_000, || receiver().is_some_and(|r| child_pid() > 0 && r.pid == child_pid())).await;
            let first = child_pid();

            if end.starts_with("before") {
                if end == "before-parent" {
                    let _ = parent.kill();
                    let _ = parent.wait();
                } else {
                    fs::remove_file(&bundle).unwrap();
                    send_cmd("-");
                }
                wait_until(4_000, || receiver().is_none()).await;
                wait_until(3_000, || session_start(first, Platform::CURRENT).is_none()).await;
                assert!(!Path::new(&claim_path).exists(), "{end}: claim file must not exist");
                sender.close().await.unwrap();
                let _ = parent.kill();
                let _ = parent.wait();
                return;
            }

            // Stale claim pointing to wrong startTicks is replaced cleanly when children disconnect.
            write_mode_0600(&claim_path, &json!({ "pid": first, "startTicks": "1" }).to_string());
            send_cmd("+");
            wait_until(4_000, || child_pid() > 0 && child_pid() != first).await;
            let second = child_pid();
            send_cmd("--");
            wait_until(5_000, || receiver().is_some_and(|r| r.pid != first && r.pid != second)).await;
            let keeper_pid = receiver().unwrap().pid;
            let claim_json: Value = serde_json::from_str(&fs::read_to_string(&claim_path).unwrap()).unwrap();
            assert_eq!(
                claim_json,
                json!({ "pid": keeper_pid, "startTicks": session_start(keeper_pid, Platform::CURRENT).unwrap() })
            );

            if end == "bundle" {
                sender.tick().await.unwrap();
                KeeperFile::new(&state, parent_id.clone(), Platform::CURRENT, None)
                    .unwrap()
                    .handover(None)
                    .await
                    .unwrap();
                let bridge = sender.current(None).unwrap().bridge;
                let err = bridge.send_message(&bridge_id, Some(&"retry me".into()), false).await.unwrap_err();
                assert!(err.to_string().contains("unavailable"), "expected unavailable: {err}");
                let status = bridge.status().unwrap();
                let msgs = match status.get("messages") {
                    Some(Lossless::Array(v)) => v,
                    other => panic!("expected messages array, got {other:?}"),
                };
                assert_eq!(msgs.len(), 0);
            }

            if end == "parent" {
                sender.tick().await.unwrap();
                let bridge = sender.current(None).unwrap().bridge;
                let sent = bridge.send_message(&bridge_id, Some(&"keeper delivery".into()), false).await.unwrap();
                let mailbox = join(&[&root_str, "asb-mcode-mailbox", &session]);
                let msg_path = format!("{mailbox}.msg");
                wait_until(4_000, || Path::new(&msg_path).exists()).await;
                let db = Connection::open(join(&[&state, &format!("{bridge_id}.sqlite")])).unwrap();
                db.execute(
                    "UPDATE messages SET released_from_hold=1 WHERE id=?1",
                    [sent.message_id.as_deref().unwrap()],
                )
                .unwrap();
                drop(db);
                let msg_json: Value = serde_json::from_str(&fs::read_to_string(&msg_path).unwrap()).unwrap();
                let input_id = msg_json["id"].as_str().unwrap().to_owned();
                let taken =
                    take_mcode_mailbox(&StopHook { conversation_id: &session, continuation_active: false }, &env)
                        .unwrap()
                        .expect("taken text")
                        .to_string_lossy();
                assert!(taken.contains("keeper delivery"));
                assert_eq!(fs::read_to_string(format!("{mailbox}.taken")).unwrap(), input_id);

                send_cmd("+");
                wait_until(4_000, || child_pid() > 0 && child_pid() != second).await;
                assert_eq!(receiver().map(|r| r.pid), Some(keeper_pid));

                let records = mcode_records_dir(&env, &root_str, Platform::CURRENT);
                make_dir(&records);
                let now_ms = js::now_ms();
                write_mode_0600(
                    &join(&[&records, &format!("{session}.json")]),
                    &json!({
                        "agyPid": parent_pid,
                        "agyStartTicks": parent_ticks,
                        "conversationId": session,
                        "workspace": root_str,
                        "event": "PreInvocation",
                        "state": "working",
                        "stateAtMs": now_ms,
                        "createdAtMs": now_ms,
                    })
                    .to_string(),
                );
                wait_until(4_000, || {
                    let Ok(status) = bridge.status() else { return false };
                    let Some(Lossless::Array(msgs)) = status.get("messages") else { return false };
                    matches!(
                        msgs.first().and_then(|m| m.get("status")),
                        Some(Lossless::String(u)) if u.to_string_lossy() == "delivered"
                    )
                })
                .await;
            } else {
                send_cmd("+");
            }

            wait_until(5_000, || !Path::new(&claim_path).exists() && receiver().is_some_and(|r| r.pid == child_pid()))
                .await;
            if end == "bundle" {
                let bridge = sender.current(None).unwrap().bridge;
                bridge.send_message(&bridge_id, Some(&"retry me".into()), false).await.unwrap();
                let status = bridge.status().unwrap();
                let Some(Lossless::Array(msgs)) = status.get("messages") else { panic!("expected messages array") };
                assert_eq!(msgs.len(), 1);
            }

            send_cmd("-");
            wait_until(5_000, || Path::new(&claim_path).exists() && receiver().is_some_and(|r| r.pid != child_pid()))
                .await;
            let last_keeper = receiver().unwrap().pid;
            if end == "parent" {
                let bridge = sender.current(None).unwrap().bridge;
                let status = bridge.status().unwrap();
                let Some(Lossless::Array(msgs)) = status.get("messages") else { panic!("expected messages array") };
                assert_eq!(msgs.len(), 1);
                assert!(!Path::new(&join(&[&root_str, "asb-mcode-mailbox", &format!("{session}.msg")])).exists());
                let _ = parent.kill();
                let _ = parent.wait();
            } else {
                fs::remove_file(&bundle).unwrap();
            }
            wait_until(5_000, || !Path::new(&claim_path).exists() && receiver().is_none()).await;
            wait_until(4_000, || session_start(last_keeper, Platform::CURRENT).is_none()).await;

            sender.close().await.unwrap();
            let _ = parent.kill();
            let _ = parent.wait();
        });
    }
}

#[cfg(unix)]
fn test_mcode_sigkill_and_concurrent_servers() {
    let exe = path_str(own_program().unwrap());
    let session = format!("mvs_{}", "c".repeat(32));
    run_local(async {
        let root = temp_dir("asb-sigkill-");
        let root_str = path_str(root.path());
        let config = join(&[&root_str, "config"]);
        let bundle = join(&[&root_str, "receiver.js"]);
        fs::write(&bundle, "// marker").unwrap();

        let env = test_env(&[
            ("HOME", &root_str),
            ("XDG_RUNTIME_DIR", &root_str),
            ("XDG_STATE_HOME", &root_str),
            ("CLAUDE_CONFIG_DIR", &config),
            ("ASB_MCODE_SESSION", &session),
        ]);
        let mut parent = Command::new(&exe)
            .args(["--fake-parent", "mcode", &exe, &bundle, &root_str])
            .current_dir(&root_str)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let parent_pid = parent.id();
        let parent_ticks = session_start(parent_pid, Platform::CURRENT).unwrap();
        let state = mcode_state(&env, &root_str, Platform::CURRENT);
        let claim_path = join(&[&state, &format!("keeper-{parent_pid}-{parent_ticks}.json")]);
        let bridge_id = mcode_bridge_id(&session);
        let child_pid_file = join(&[&root_str, "child"]);
        let child_pid =
            || fs::read_to_string(&child_pid_file).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
        let receiver = || {
            peers(&config)
                .unwrap_or_default()
                .into_iter()
                .find(|row| row.entrypoint.as_deref() == Some("mcode-asb-bridge") && row.session_id == bridge_id)
        };
        let mut parent_in = parent.stdin.take().unwrap();
        let mut send_cmd = |s: &str| {
            parent_in.write_all(s.as_bytes()).unwrap();
            parent_in.flush().unwrap();
        };

        // Start server 1, then SIGKILL it: no keeper is created, and server 2 claims cleanly.
        send_cmd("+");
        wait_until(4_000, || receiver().is_some_and(|r| child_pid() > 0 && r.pid == child_pid())).await;
        let first = child_pid();
        send_cmd("k");
        wait_until(3_000, || session_start(first, Platform::CURRENT).is_none()).await;
        assert!(!Path::new(&claim_path).exists());

        send_cmd("+");
        wait_until(4_000, || {
            child_pid() > 0 && child_pid() != first && receiver().is_some_and(|r| r.pid == child_pid())
        })
        .await;
        let second = child_pid();
        // Start a second concurrent server while server 2 owns the receiver: still exactly one receiver!
        send_cmd("+");
        wait_until(4_000, || child_pid() > 0 && child_pid() != second).await;
        let third = child_pid();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let rows: Vec<_> =
            peers(&config).unwrap_or_default().into_iter().filter(|r| r.session_id == bridge_id).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pid, second);

        // Close both servers concurrently -> exactly one keeper takes over.
        send_cmd("--");
        wait_until(5_000, || {
            Path::new(&claim_path).exists() && receiver().is_some_and(|r| r.pid != second && r.pid != third)
        })
        .await;
        let keeper_pid = receiver().unwrap().pid;

        // Kill fake parent -> keeper exits cleanly and deletes claim + registry row.
        let _ = parent.kill();
        let _ = parent.wait();
        wait_until(5_000, || !Path::new(&claim_path).exists() && receiver().is_none()).await;
        wait_until(4_000, || session_start(keeper_pid, Platform::CURRENT).is_none()).await;
    });
}

#[cfg(unix)]
fn test_mcode_0_15_8_keeper_interop() {
    let baseline = std::env::var("ASB_BASELINE").expect("set ASB_BASELINE");
    let mcode_ts = join(&[&baseline, "bridge", "src", "mcode.ts"]);
    let bun_bin = asb_core::platform_paths::find_bun(
        Platform::CURRENT,
        &asb_core::platform::current_env(),
        asb_core::platform_paths::executable_file,
    )
    .unwrap()
    .expect("Bun is not on PATH");

    let exe = path_str(own_program().unwrap());
    let session = format!("mvs_{}", "d".repeat(32));
    run_local(async {
        let root = temp_dir("asb-interop-");
        let root_str = path_str(root.path());
        let config = join(&[&root_str, "config"]);
        let bun_bundle = join(&[&root_str, "bun-mcode.js"]);
        let rust_bundle = join(&[&root_str, "receiver.js"]);
        fs::write(&rust_bundle, "// rust marker").unwrap();

        // Build the 0.15.8 Bun mcode.js bundle once into the temp dir.
        let build_status = Command::new(&bun_bin)
            .args(["build", "--target=bun", "--outfile", &bun_bundle, &mcode_ts])
            .status()
            .expect("bun build mcode.ts");
        assert!(build_status.success(), "bun build mcode.ts failed");

        let env = test_env(&[
            ("HOME", &root_str),
            ("XDG_RUNTIME_DIR", &root_str),
            ("XDG_STATE_HOME", &root_str),
            ("CLAUDE_CONFIG_DIR", &config),
            ("ASB_MCODE_SESSION", &session),
        ]);

        // Direction 1: 0.15.8 Bun server -> spawns 0.15.8 Bun keeper -> Rust server hands over cleanly!
        let mut parent = Command::new(&exe)
            .args(["--fake-parent", "mcode", &bun_bin, &bun_bundle, &root_str])
            .current_dir(&root_str)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let parent_pid = parent.id();
        let parent_ticks = session_start(parent_pid, Platform::CURRENT).unwrap();
        let state = mcode_state(&env, &root_str, Platform::CURRENT);
        let claim_path = join(&[&state, &format!("keeper-{parent_pid}-{parent_ticks}.json")]);
        let bridge_id = mcode_bridge_id(&session);
        let receiver = || {
            peers(&config)
                .unwrap_or_default()
                .into_iter()
                .find(|row| row.entrypoint.as_deref() == Some("mcode-asb-bridge") && row.session_id == bridge_id)
        };
        let child_pid_file = join(&[&root_str, "child"]);
        let child_pid =
            || fs::read_to_string(&child_pid_file).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
        let mut parent_in = parent.stdin.take().unwrap();
        parent_in.write_all(b"+").unwrap();
        parent_in.flush().unwrap();
        wait_until(5_000, || receiver().is_some_and(|r| child_pid() > 0 && r.pid == child_pid())).await;
        let bun_server_pid = child_pid();
        parent_in.write_all(b"-").unwrap();
        parent_in.flush().unwrap();
        wait_until(5_000, || Path::new(&claim_path).exists() && receiver().is_some_and(|r| r.pid != bun_server_pid))
            .await;
        let bun_keeper_pid = receiver().unwrap().pid;

        // Now hand over from the 0.15.8 Bun keeper using Rust KeeperFile!
        let parent_id = KeeperIdentity {
            agy_pid: parent_pid,
            agy_start_ticks: parent_ticks.clone(),
            kitty_pid: None,
            kitty_window_id: None,
            kitty_listen_on: None,
        };
        let kf = KeeperFile::new(&state, parent_id.clone(), Platform::CURRENT, None).unwrap();
        kf.handover(None).await.unwrap();
        wait_until(4_000, || {
            !Path::new(&claim_path).exists() && session_start(bun_keeper_pid, Platform::CURRENT).is_none()
        })
        .await;

        // Direction 2: Rust KeeperFile starts a Rust keeper -> 0.15.8 Bun server connects and hands over from Rust keeper!
        kf.start(&rust_bundle, &env).await.unwrap();
        wait_until(5_000, || Path::new(&claim_path).exists() && receiver().is_some()).await;
        let rust_keeper_pid = receiver().unwrap().pid;
        assert_ne!(rust_keeper_pid, bun_keeper_pid);

        // Start a 0.15.8 Bun MCP server under the same parent: it must hand over from the Rust keeper!
        parent_in.write_all(b"+").unwrap();
        parent_in.flush().unwrap();
        wait_until(6_000, || !Path::new(&claim_path).exists() && receiver().is_some_and(|r| r.pid != rust_keeper_pid))
            .await;
        wait_until(4_000, || session_start(rust_keeper_pid, Platform::CURRENT).is_none()).await;

        let _ = parent.kill();
        let _ = parent.wait();
        wait_until(4_000, || receiver().is_none()).await;
    });
}

#[cfg(unix)]
fn test_agy_stdio_and_cli_error_paths() {
    use std::os::unix::fs::PermissionsExt as _;

    let exe = path_str(own_program().unwrap());
    run_local(async {
        let root = temp_dir("asb-agy-proc-");
        let root_str = path_str(root.path());
        let config = join(&[&root_str, "config"]);
        let agy_bundle = join(&[&root_str, "agy.js"]);
        let mcode_bundle = join(&[&root_str, "mcode.js"]);
        fs::write(&agy_bundle, "// agy marker").unwrap();
        fs::write(&mcode_bundle, "// mcode marker").unwrap();

        let env = test_env(&[
            ("HOME", &root_str),
            ("XDG_RUNTIME_DIR", &root_str),
            ("XDG_STATE_HOME", &root_str),
            ("CLAUDE_CONFIG_DIR", &config),
        ]);

        // 1. mcode --keep invalid CLI inputs exit 1.
        for bad_args in [
            vec![mcode_bundle.clone(), "--keep".into()],
            vec![mcode_bundle.clone(), "--keep".into(), "{bad".into()],
            vec![mcode_bundle.clone(), "--keep".into(), r#"{"agyPid":-1,"agyStartTicks":"1"}"#.into()],
            vec![mcode_bundle.clone(), "--keep".into(), r#"{"agyPid":10,"agyStartTicks":"1","extra":true}"#.into()],
        ] {
            let out = Command::new(&exe).args(&bad_args).env_clear().envs(&env).output().unwrap();
            assert_eq!(out.status.code(), Some(1), "expected exit 1 for {bad_args:?}");
        }

        // 2. mcode --keep when not owner in claim file exits 0 without touching claim file.
        let state = mcode_state(&env, &root_str, Platform::CURRENT);
        make_dir(&state);
        let claim_path = join(&[&state, "keeper-999-123.json"]);
        write_mode_0600(&claim_path, r#"{"pid":888,"startTicks":"777"}"#);
        let out = Command::new(&exe)
            .args([&mcode_bundle, "--keep", r#"{"agyPid":999,"agyStartTicks":"123"}"#])
            .env_clear()
            .envs(&env)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(fs::read_to_string(&claim_path).unwrap(), r#"{"pid":888,"startTicks":"777"}"#);

        // 3. agy MCP server over real stdio with no agy ancestor (reparented via --orphan so running inside agy does not leak into /proc ancestry).
        let mut child = Command::new(&exe)
            .args(["--orphan", &exe, &agy_bundle])
            .env_clear()
            .envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = io::BufReader::new(child.stdout.take().unwrap());
        let mut cin = child.stdin.take().unwrap();
        // Reap the short-lived --orphan launcher immediately so --orphan-run is reparented to init/systemd.
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(0));
        {
            writeln!(
                cin,
                "{}",
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": {},
                        "clientInfo": { "name": "test", "version": "1" }
                    }
                })
            )
            .unwrap();
            writeln!(cin, "{}", json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })).unwrap();
            writeln!(
                cin,
                "{}",
                json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "status", "arguments": {} } })
            )
            .unwrap();
            cin.flush().unwrap();
            let mut lines = Vec::new();
            for _ in 0..3 {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                lines.push(serde_json::from_str::<Value>(&line).unwrap());
            }
            assert_eq!(lines[0]["id"], 1);
            assert_eq!(lines[0]["result"]["serverInfo"]["name"], "asb-bridge");
            let tool_names: Vec<&str> =
                lines[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
            assert_eq!(tool_names, vec!["list_sessions", "send_message", "status", "inbox"]);
            assert_eq!(lines[2]["result"]["isError"], true);
            assert_eq!(lines[2]["result"]["content"][0]["text"], "ASB could not find the agy parent process.");
            drop(cin);
        }
        // Drain stdout until EOF so we confirm the reparented child exited cleanly after stdin closed.
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        assert!(rest.is_empty());

        // 4. mcode with non-private state dir fails before MCP reply (BRH-140).
        let bad_root = temp_dir("asb-bad-state-");
        let bad_str = path_str(bad_root.path());
        let bad_state = join(&[&bad_str, ".local", "state", "asb-bridge", "mcode"]);
        fs::create_dir_all(&bad_state).unwrap();
        fs::set_permissions(&bad_state, fs::Permissions::from_mode(0o755)).unwrap();
        let bad_env = test_env(&[("HOME", &bad_str), ("XDG_RUNTIME_DIR", &bad_str), ("CLAUDE_CONFIG_DIR", &config)]);
        // Run mcode as child of a shell with argv[0] = "mcode" so mcode_process matches the parent.
        let out = Command::new("sh")
            .args(["-c", "\"$1\" \"$2\"", "mcode", &exe, &mcode_bundle])
            .env_clear()
            .envs(&bad_env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty(), "expected no MCP stdout before state dir check");

        // 5. Real agy process (via symlinked `agy` parent so /proc/<pid>/comm == "agy"): binds record,
        //    takes mailbox message, and exits when bundle file is removed.
        let agy_link = join(&[&root_str, "agy"]);
        std::os::unix::fs::symlink(&exe, &agy_link).unwrap();
        let mut agy_parent = Command::new(&agy_link)
            .args(["--fake-parent", "agy", &exe, &agy_bundle, &root_str])
            .current_dir(&root_str)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let agy_pid = agy_parent.id();
        let agy_ticks = session_start(agy_pid, Platform::CURRENT).unwrap();
        let conv_id = random_uuid();
        let rec_dir = asb_core::platform_paths::records_dir("agy", &env, &root_str, Platform::CURRENT);
        make_dir(&rec_dir);
        let now_ms = js::now_ms();
        write_mode_0600(
            &join(&[&rec_dir, &format!("{conv_id}.json")]),
            &json!({
                "conversationId": conv_id,
                "workspace": root_str,
                "state": "done",
                "event": "Stop",
                "stateAtMs": now_ms,
                "createdAtMs": now_ms,
                "agyPid": agy_pid,
                "agyStartTicks": agy_ticks,
            })
            .to_string(),
        );
        let mut agy_in = agy_parent.stdin.take().unwrap();
        agy_in.write_all(b"+").unwrap();
        agy_in.flush().unwrap();
        let child_pid_file = join(&[&root_str, "child"]);
        wait_until(4_000, || {
            peers(&config)
                .unwrap_or_default()
                .iter()
                .any(|p| p.entrypoint.as_deref() == Some("agy-asb-bridge") && p.session_id == conv_id)
        })
        .await;
        let agy_child_pid: u32 = fs::read_to_string(&child_pid_file).unwrap().trim().parse().unwrap();
        // Removing bundle file must end the agy receiver cleanly!
        fs::remove_file(&agy_bundle).unwrap();
        wait_until(4_000, || {
            peers(&config).unwrap_or_default().iter().all(|p| p.session_id != conv_id)
                && session_start(agy_child_pid, Platform::CURRENT).is_none()
        })
        .await;
        let _ = take_agy_mailbox(&StopHook { conversation_id: &conv_id, continuation_active: false }, &env);
        let _ = agy_parent.kill();
        let _ = agy_parent.wait();
    });
}

#[cfg(unix)]
fn test_second_sigterm_agy_once_vs_mcode_on() {
    use std::os::unix::process::ExitStatusExt as _;

    let exe = path_str(own_program().unwrap());
    let root = temp_dir("asb-sig-test-");
    let root_str = path_str(root.path());

    // 1. agy uses `once`: catches first SIGTERM (stays alive during shutdown), second SIGTERM kills it with signal 15.
    let mut agy_child = Command::new(&exe)
        .args(["--signal-test", "agy", &root_str])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        let mut reader = io::BufReader::new(agy_child.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready");
        let pid = rustix::process::Pid::from_raw(agy_child.id() as i32).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(agy_child.try_wait().unwrap().is_none(), "agy should still be in graceful shutdown after 1st SIGTERM");
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    }
    let agy_status = agy_child.wait().unwrap();
    assert_eq!(agy_status.signal(), Some(libc::SIGTERM), "agy must die by second SIGTERM: {agy_status:?}");

    // 2. mcode uses `on`: catches first AND second SIGTERM during shutdown and exits cleanly with code 0.
    let mut mcode_child = Command::new(&exe)
        .args(["--signal-test", "mcode", &root_str])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        let mut reader = io::BufReader::new(mcode_child.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready");
        let pid = rustix::process::Pid::from_raw(mcode_child.id() as i32).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(mcode_child.try_wait().unwrap().is_none(), "mcode should still be shutting down after 1st SIGTERM");
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(mcode_child.try_wait().unwrap().is_none(), "mcode must ignore 2nd SIGTERM during shutdown");
    }
    let mcode_status = mcode_child.wait().unwrap();
    assert_eq!(mcode_status.code(), Some(0), "mcode must ignore second SIGTERM and exit 0: {mcode_status:?}");
}

#[cfg(unix)]
fn test_fake_kitty_on_path_delivers_peer_message_end_to_end() {
    use std::os::unix::fs::PermissionsExt as _;

    let exe = path_str(own_program().unwrap());
    run_local(async {
        let root = temp_dir("asb-fake-kitty-");
        let root_str = path_str(root.path());
        let bin_dir = join(&[&root_str, "bin"]);
        let config = join(&[&root_str, "config"]);
        make_dir(&bin_dir);
        let kitty_log = join(&[&root_str, "kitty.log"]);
        let kitty_state = join(&[&root_str, "kitty.typed"]);
        let kitty_sock = join(&[&root_str, "kitty.sock"]);
        // Create a real Unix socket owned by this user so kitty_focus_target accepts it.
        let _sock_listener = std::os::unix::net::UnixListener::bind(&kitty_sock).unwrap();
        fs::set_permissions(&kitty_sock, fs::Permissions::from_mode(0o600)).unwrap();

        // Made-up `kitty` executable on PATH: logs argv/stdin and renders an empty agy prompt until send-text runs.
        let fake_kitty = join(&[&bin_dir, "kitty"]);
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{kitty_log}'\ncase \"$4\" in\n  get-text)\n    if [ -f '{kitty_state}' ]; then\n      BODY=$(cat '{kitty_state}')\n      printf 'case output\\n╭───────────╮\\n│ › %s   │\\n╰───────────╯\\n' \"$BODY\"\n    else\n      printf 'case output\\n╭───────────╮\\n│ ›    │\\n╰───────────╯\\n'\n    fi\n    ;;\n  send-text)\n    cat > '{kitty_state}'\n    ;;\n  send-key)\n    printf 'KEY:%s\\n' \"$7\" >> '{kitty_log}'\n    ;;\nesac\n"
        );
        fs::write(&fake_kitty, script).unwrap();
        fs::set_permissions(&fake_kitty, fs::Permissions::from_mode(0o700)).unwrap();

        let agy_bundle = join(&[&root_str, "agy.js"]);
        fs::write(&agy_bundle, "// marker").unwrap();

        // Symlinked process hierarchy: kitty -> agy -> agy.js so real /proc ancestry passes kitty_focus_target!
        let kitty_link = join(&[&root_str, "kitty"]);
        let agy_link = join(&[&root_str, "agy"]);
        std::os::unix::fs::symlink(&exe, &kitty_link).unwrap();
        std::os::unix::fs::symlink(&exe, &agy_link).unwrap();

        let path_env = format!("{bin_dir}:{}", std::env::var("PATH").unwrap_or_default());
        let env = test_env(&[
            ("HOME", &root_str),
            ("XDG_RUNTIME_DIR", &root_str),
            ("XDG_STATE_HOME", &root_str),
            ("CLAUDE_CONFIG_DIR", &config),
            ("PATH", &path_env),
        ]);

        // kitty parent spawns agy parent, which writes its own PID to `agy_pid` and spawns agy.js on `+`.
        let mut kitty_parent = Command::new(&kitty_link)
            .args(["--exec-child", &agy_link, "--fake-parent", "agy", &exe, &agy_bundle, &root_str])
            .current_dir(&root_str)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let kitty_pid = kitty_parent.id();
        let agy_pid_file = join(&[&root_str, "exec_child.pid"]);
        wait_until(4_000, || Path::new(&agy_pid_file).exists()).await;
        let agy_pid: u32 = fs::read_to_string(&agy_pid_file).unwrap().trim().parse().unwrap();
        let agy_ticks = session_start(agy_pid, Platform::CURRENT).unwrap();

        let conv_id = random_uuid();
        let rec_dir = asb_core::platform_paths::records_dir("agy", &env, &root_str, Platform::CURRENT);
        make_dir(&rec_dir);
        let now_ms = js::now_ms() - 2_000;
        write_mode_0600(
            &join(&[&rec_dir, &format!("{conv_id}.json")]),
            &json!({
                "conversationId": conv_id,
                "workspace": root_str,
                "state": "done",
                "event": "Stop",
                "stateAtMs": now_ms,
                "createdAtMs": now_ms,
                "agyPid": agy_pid,
                "agyStartTicks": agy_ticks,
                "kittyPid": kitty_pid.to_string(),
                "kittyWindowId": "7",
                "kittyListenOn": format!("unix:{kitty_sock}"),
            })
            .to_string(),
        );

        let mut kin = kitty_parent.stdin.take().unwrap();
        kin.write_all(b"+").unwrap();
        kin.flush().unwrap();
        wait_until(4_000, || {
            peers(&config)
                .unwrap_or_default()
                .iter()
                .any(|p| p.entrypoint.as_deref() == Some("agy-asb-bridge") && p.session_id == conv_id)
        })
        .await;

        // Send a peer message to the live agy receiver: fake kitty on PATH must receive the text and Enter!
        let receiver = asb_bridge::peer::find_peer(&config, &conv_id).unwrap();
        let sender_inbox = asb_bridge::peer::inbox(&root_str, |_| Ok(()), Some("sender.sock"), None).unwrap();
        let ppid = rustix::process::getppid().map_or(1, |p| p.as_raw_nonzero().get() as u32);
        let sender_reg = asb_bridge::peer::register(
            &config,
            &random_uuid(),
            &sender_inbox.address,
            &root_str,
            "idle",
            None,
            asb_bridge::peer::RegisterIdentity {
                pid: ppid,
                proc_start: None,
                entrypoint: Some("cli".into()),
                name_base: Some(std::rc::Rc::new(|_, _| "Fixture".into())),
                extra: Default::default(),
            },
        )
        .await
        .unwrap();
        let frame = Lossless::from(json!({
            "msgV": 1,
            "type": "user",
            "msg_id": random_uuid(),
            "from": sender_inbox.address,
            "session_id": conv_id,
            "message": { "role": "user", "content": "hello-fake-kitty" }
        }));
        assert!(
            asb_bridge::peer::send_frames(&config, &receiver, &[frame], asb_bridge::peer::SendOptions::default(),)
                .await
                .unwrap()
        );

        wait_until(6_000, || fs::read_to_string(&kitty_log).map(|s| s.contains("KEY:enter")).unwrap_or(false)).await;
        let typed = fs::read_to_string(&kitty_state).unwrap();
        assert!(typed.contains("hello-fake-kitty"), "typed was: {typed}");
        let log = fs::read_to_string(&kitty_log).unwrap();
        assert!(log.contains("send-text --match id:7 --bracketed-paste=disable --stdin"), "log was: {log}");

        let _ = sender_reg.close();
        sender_inbox.close().await.unwrap();
        let _ = kitty_parent.kill();
        let _ = kitty_parent.wait();
    });
}

#[cfg(unix)]
fn test_kitty_helper_fast_fail_max_buffer_and_sigterm_on_timeout() {
    use std::os::unix::fs::PermissionsExt as _;

    let exe = path_str(own_program().unwrap());
    let root = temp_dir("asb-kitty-helper-");
    let root_str = path_str(root.path());
    let bin_dir = join(&[&root_str, "bin"]);
    make_dir(&bin_dir);
    let term_marker = join(&[&root_str, "got-sigterm"]);
    let fake_kitty = join(&[&bin_dir, "kitty"]);
    let script = format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
           big)\n\
             head -c 600000 /dev/zero | tr '\\0' 'a'\n\
             sleep 5\n\
             ;;\n\
           slow)\n\
             sleep 10 &\n\
             p=$!\n\
             trap 'kill $p 2>/dev/null; printf term > \"{term_marker}.tmp\" && mv \"{term_marker}.tmp\" \"{term_marker}\"; exit 0' TERM\n\
             wait $p\n\
             ;;\n\
           child)\n\
             sleep 4 &\n\
             ;;\n\
         esac\n"
    );
    fs::write(&fake_kitty, script).unwrap();
    fs::set_permissions(&fake_kitty, fs::Permissions::from_mode(0o700)).unwrap();

    let path_env = format!("{bin_dir}:{}", std::env::var("PATH").unwrap_or_default());
    let out =
        Command::new(&exe).args(["--kitty-test", &term_marker, &fake_kitty]).env("PATH", &path_env).output().unwrap();
    assert!(out.status.success(), "kitty-test failed: {}", String::from_utf8_lossy(&out.stderr));
}

#[cfg(unix)]
fn run_signal_test_helper(provider: &str, root: &str) -> i32 {
    run_local(async {
        let config = join(&[root, "claude"]);
        let env = test_env(&[("HOME", root), ("XDG_RUNTIME_DIR", root), ("CLAUDE_CONFIG_DIR", &config)]);
        let slow_read: asb_bridge::agy::ReadRecordsFn = std::rc::Rc::new(|| {
            Box::pin(async {
                // Keeps an in-flight poll busy for 500 ms so a second SIGTERM arrives during shutdown!
                tokio::time::sleep(Duration::from_millis(500)).await;
                Ok(Vec::new())
            })
        });
        if provider == "agy" {
            let mut cfg = AgyBindConfig::new(
                Some(asb_core::focus::ProcessIdentity { pid: std::process::id(), start_ticks: "1".into() }),
                env.clone(),
                root.to_owned(),
                Platform::Linux,
            );
            cfg.kitty_delivery = false;
            cfg.read = slow_read;
            cfg.start_of = std::rc::Rc::new(|_| Box::pin(async { Some("1".to_owned()) }));
            let binding = AgyBinding::new(cfg);
            let b_kick = binding.clone();
            tokio::task::spawn_local(async move {
                let _ = b_kick.tick().await;
            });
            let srv = tokio::task::spawn_local(async move {
                let _ =
                    run_agy_server_io(binding, env, StdinReader::spawn(), StdoutWriter, Duration::from_secs(60), true)
                        .await;
            });
            // Yield so the server installs its SIGTERM handler before signaling readiness.
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            println!("ready");
            let _ = io::stdout().flush();
            let _ = srv.await;
            0
        } else {
            let mut cfg = McodeBindConfig::new(
                Some(KeeperIdentity {
                    agy_pid: std::process::id(),
                    agy_start_ticks: "1".into(),
                    kitty_pid: None,
                    kitty_window_id: None,
                    kitty_listen_on: None,
                }),
                env.clone(),
                root.to_owned(),
                Platform::Linux,
                None,
            );
            cfg.kitty_delivery = false;
            cfg.read = slow_read;
            cfg.start_of = std::rc::Rc::new(|_| Box::pin(async { Some("1".to_owned()) }));
            let binding = McodeBinding::new(cfg).unwrap();
            let b_kick = binding.clone();
            tokio::task::spawn_local(async move {
                let _ = b_kick.tick().await;
            });
            let srv = tokio::task::spawn_local(async move {
                let _ = run_mcode_server_io(
                    binding,
                    None,
                    String::new(),
                    env,
                    std::rc::Rc::new(|| false),
                    StdinReader::spawn(),
                    StdoutWriter,
                    Duration::from_secs(60),
                    true,
                )
                .await;
            });
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            println!("ready");
            let _ = io::stdout().flush();
            let _ = srv.await;
            0
        }
    })
}

fn main() {
    start(Runtime::Bun);
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--orphan") {
        let exe = own_program().unwrap();
        let my_pid = std::process::id().to_string();
        let mut cmd = Command::new(exe);
        cmd.arg("--orphan-run")
            .arg(&my_pid)
            .args(&args[2..])
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        // Intentional orphan launcher: exits immediately so init/systemd reaps the grandchild.
        #[allow(clippy::zombie_processes)]
        let _child = cmd.spawn().expect("spawn orphan runner");
        exit(0);
    }
    #[cfg(unix)]
    if args.get(1).map(String::as_str) == Some("--orphan-run") {
        let old_ppid: u32 = args[2].parse().unwrap();
        while rustix::process::getppid().map_or(0, |p| p.as_raw_nonzero().get() as u32) == old_ppid {
            std::thread::sleep(Duration::from_millis(5));
        }
        let status = Command::new(&args[3])
            .args(&args[4..])
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .expect("spawn target after reparent");
        finish();
        exit(status.code().unwrap_or(1));
    }
    if args.get(1).map(String::as_str) == Some("--fake-parent") {
        let code = run_fake_parent(&args[2..]);
        finish();
        exit(code);
    }
    #[cfg(unix)]
    if args.get(1).map(String::as_str) == Some("--exec-child") {
        let mut child = Command::new(&args[2])
            .args(&args[3..])
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn exec-child");
        let work_dir = args.last().expect("work_dir");
        fs::write(join(&[work_dir, "exec_child.pid"]), child.id().to_string()).unwrap();
        let status = child.wait().unwrap();
        finish();
        exit(status.code().unwrap_or(1));
    }
    #[cfg(unix)]
    if args.get(1).map(String::as_str) == Some("--signal-test") {
        let code = run_signal_test_helper(&args[2], &args[3]);
        finish();
        exit(code);
    }
    #[cfg(unix)]
    if args.get(1).map(String::as_str) == Some("--kitty-test") {
        let (term_marker, fake_kitty) = (args[2].clone(), args[3].clone());
        run_local(async move {
            // 1. Over-512 KiB stdout fails immediately via try_join! without waiting for the 5 s sleep or 3 s timeout.
            let t0 = Instant::now();
            let err = asb_bridge::terminal_host::kitty(&["big".into()], None).await.unwrap_err();
            assert!(err.to_string().contains("maxBuffer"), "unexpected err: {err}");
            assert!(t0.elapsed() < Duration::from_secs(2), "took too long: {:?}", t0.elapsed());

            // 2. The time limit sends SIGTERM. A program that ends well after it is no error, as in `execFile`.
            assert_eq!(asb_bridge::terminal_host::kitty(&["slow".into()], None).await.unwrap(), "");
            assert_eq!(fs::read_to_string(&term_marker).unwrap(), "term");

            // 3. The program ends well and leaves a child that holds its output for longer than the time limit.
            assert_eq!(asb_bridge::terminal_host::kitty(&["child".into()], None).await.unwrap(), "");

            // 4. Bun starts no script without a `#!` line.
            fs::write(&fake_kitty, "exit 0\n").unwrap();
            asb_bridge::terminal_host::kitty(&["any".into()], None).await.unwrap_err();
            asb_bridge::terminal_host::kitty(&["any".into()], Some("text")).await.unwrap_err();
        });
        finish();
        exit(0);
    }
    if let Some(first) = args.get(1) {
        if first.ends_with("agy.js") {
            let code = run_local(run_agy_cli(first));
            finish();
            exit(code);
        }
        if first.ends_with("mcode.js") || first.ends_with("receiver.js") {
            let code = run_local(run_mcode_cli(first, &args[2..]));
            finish();
            exit(code);
        }
    }

    // As in libtest: `--ignored` runs only the test that needs Bun and `ASB_BASELINE`, and another word is a part of a name.
    // The keeper and its identity read `/proc`, so another Unix system runs only the two tests without them.
    #[cfg(target_os = "linux")]
    let tests: [(&str, bool, fn()); 9] = [
        ("agy_stdio_and_cli_error_paths", false, test_agy_stdio_and_cli_error_paths),
        ("second_sigterm_agy_once_vs_mcode_on", false, test_second_sigterm_agy_once_vs_mcode_on),
        ("kitty_helper_limits", false, test_kitty_helper_fast_fail_max_buffer_and_sigterm_on_timeout),
        ("fake_kitty_delivers_peer_message", false, test_fake_kitty_on_path_delivers_peer_message_end_to_end),
        ("mcode_sigkill_and_concurrent_servers", false, test_mcode_sigkill_and_concurrent_servers),
        ("mcode_handover_all_four_modes", false, test_mcode_handover_all_four_modes),
        ("mcode_cli_error_prefixes_and_identity_patterns", false, test_mcode_cli_error_prefixes_and_identity_patterns),
        (
            "mcode_keeper_lives_behind_the_bun_that_was_published",
            false,
            test_mcode_keeper_lives_behind_the_bun_that_was_published,
        ),
        ("mcode_0_15_8_keeper_interop", true, test_mcode_0_15_8_keeper_interop),
    ];
    #[cfg(all(unix, not(target_os = "linux")))]
    let tests: [(&str, bool, fn()); 2] = [
        ("second_sigterm_agy_once_vs_mcode_on", false, test_second_sigterm_agy_once_vs_mcode_on),
        ("kitty_helper_limits", false, test_kitty_helper_fast_fail_max_buffer_and_sigterm_on_timeout),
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

#[cfg(unix)]
fn test_mcode_cli_error_prefixes_and_identity_patterns() {
    use std::os::unix::fs::PermissionsExt as _;

    let exe = own_program().unwrap();
    let run_case = |home: &str, extra_args: &[&str]| -> (i32, String) {
        let bundle = join(&[home, "bundle", "mcode.js"]);
        make_dir(&join(&[home, "bundle"]));
        fs::write(&bundle, "").unwrap();
        let out = Command::new(exe)
            .arg(&bundle)
            .args(extra_args)
            .env_clear()
            .env("HOME", home)
            .env("XDG_RUNTIME_DIR", join(&[home, "run"]))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).trim().to_owned())
    };

    // 1. Bad JSON gets `SyntaxError: `.
    let d1 = temp_dir("asb-r4-json-");
    let (code, err) = run_case(&path_str(d1.path()), &["--keep", "x"]);
    assert_eq!(code, 1);
    assert!(err.starts_with("SyntaxError: "), "expected SyntaxError prefix, got: {err}");

    // 2. Bad identity gets `ZodError: ` and exact JS pattern forms.
    let d2 = temp_dir("asb-r4-zod-");
    let bad_id = r#"{"agyPid":50,"agyStartTicks":"1x","kittyPid":"x","kittyListenOn":"tcp:x"}"#;
    let (code, err) = run_case(&path_str(d2.path()), &["--keep", bad_id]);
    assert_eq!(code, 1);
    assert!(err.starts_with("ZodError: "), "expected ZodError prefix, got: {err}");
    assert!(err.contains(r"/^\\d{1,20}$/"), "missing ticks pattern in: {err}");
    assert!(err.contains(r"/^\\d{1,10}$/"), "missing kittyId pattern in: {err}");
    assert!(err.contains(r"/^unix:(?:\\/|@)[^\\x00-\\x1f\\x7f]+$/"), "missing listenOn pattern in: {err}");

    // 3. Open state folder gets `error: ` prefix.
    let d3 = temp_dir("asb-r4-open-");
    let h3 = path_str(d3.path());
    let state3 = join(&[&h3, ".local", "state", "asb-bridge", "mcode"]);
    fs::create_dir_all(&state3).unwrap();
    fs::set_permissions(&state3, fs::Permissions::from_mode(0o755)).unwrap();
    let good = json!({ "agyPid": std::process::id(), "agyStartTicks": session_start(std::process::id(), Platform::CURRENT).unwrap() }).to_string();
    let (code, err) = run_case(&h3, &["--keep", &good]);
    assert_eq!(code, 1);
    assert!(
        err.starts_with("error: Socket/state directory must be private and owned by the current user"),
        "expected error: prefix, got: {err}"
    );

    // 4. File in place of state folder keeps bare `EEXIST: ` (no `error: ` prefix).
    let d4 = temp_dir("asb-r4-file-");
    let h4 = path_str(d4.path());
    let parent4 = join(&[&h4, ".local", "state", "asb-bridge"]);
    make_dir(&parent4);
    fs::write(join(&[&parent4, "mcode"]), "").unwrap();
    let (code, err) = run_case(&h4, &["--keep", &good]);
    assert_eq!(code, 1);
    assert!(err.starts_with("EEXIST: "), "expected bare EEXIST, got: {err}");
}

/// `bridge/dist/mcode.js` on Windows: an MCP server of 1.26.0 starts it with Bun as the keeper and publishes the process ID of that Bun. A shell is the
/// Bun here.
#[cfg(unix)]
fn test_mcode_keeper_lives_behind_the_bun_that_was_published() {
    let exe = path_str(own_program().unwrap());
    let ticks = |pid: u32| session_start(pid, Platform::CURRENT).unwrap();
    for (gives_pid, is_kept) in [("$$", true), ("1", false), ("", false)] {
        let root = temp_dir("asb-keeper-bun-");
        let home = path_str(root.path());
        let env = test_env(&[
            ("HOME", &home),
            ("XDG_RUNTIME_DIR", &home),
            ("XDG_STATE_HOME", &home),
            ("CLAUDE_CONFIG_DIR", &join(&[&home, "config"])),
        ]);
        let bundle = join(&[&home, "mcode.js"]);
        fs::write(&bundle, "// mcode marker").unwrap();
        let (mcode_pid, state) = (std::process::id(), mcode_state(&env, &home, Platform::CURRENT));
        let identity = json!({ "agyPid": mcode_pid, "agyStartTicks": ticks(mcode_pid) }).to_string();
        make_dir(&state);
        let claim = join(&[&state, &format!("keeper-{mcode_pid}-{}.json", ticks(mcode_pid))]);
        write_mode_0600(&claim, "");
        let script = format!("\"$1\" \"$2\" --keep \"$3\" {gives_pid}; exit $?");
        let mut bun = Command::new("sh")
            .args(["-c", &script, "bun", &exe, &bundle, &identity])
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        fs::write(&claim, json!({ "pid": bun.id(), "startTicks": ticks(bun.id()) }).to_string()).unwrap();
        if is_kept {
            std::thread::sleep(Duration::from_millis(2_500));
            assert!(bun.try_wait().unwrap().is_none(), "the keeper ended");
            // The next MCP server takes over in this way on Windows.
            fs::remove_file(&claim).unwrap();
        }
        assert_eq!(bun.wait().unwrap().code(), Some(0));
        assert_eq!(Path::new(&claim).exists(), !is_kept);
    }
}
