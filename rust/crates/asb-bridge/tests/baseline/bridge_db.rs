//! Step 1 tests and oracle for `Bridge`: database creation and migrations across all old forms,
//! damaged and locked files, `exclusive` FIFO queue, `Host`, `Runtime`, `start`, and `close`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use asb_bridge::bridge::{Bridge, Policy, Waits};
use asb_bridge::host::{Delivered, Delivery, DeliveryError, Host, Inputs, LatestInput, LocalFuture, Runtime, Target};
use asb_bridge::peer::{peers, socket_path};
use asb_bridge::placeholder::{placeholder_command, spawn_placeholder};
use asb_core::platform::Platform;
use asb_core::process::{pid_error, random_uuid, start_with};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use tokio::process::Command;

use crate::support::{env, make_dir, run, temporary, text, until};

#[derive(Default)]
struct DummyHost {
    pid: u32,
}

impl DummyHost {
    fn current() -> Rc<Self> {
        Rc::new(Self { pid: std::process::id() })
    }
}

impl Host for DummyHost {
    fn entrypoint(&self) -> &'static str {
        "codex-asb-bridge"
    }

    fn transport(&self) -> io::Result<String> {
        Ok("desktop".into())
    }

    fn remote_agent(&self) -> &'static str {
        "codex"
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn receiver_error(&self) -> &'static str {
        "dummy host has no receiver"
    }

    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
        Box::pin(async { Ok(Runtime::new("idle", "prompting")) })
    }

    fn inputs(&self, _awaiting: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>> {
        Box::pin(async {
            Ok(Inputs { latest: LatestInput::None, consumed: Vec::new(), lost: Vec::new(), withdrawn: Vec::new() })
        })
    }

    fn deliver(&self, _delivery: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>> {
        Box::pin(async { Ok(Delivered { status: "started".into(), turn_id: None }) })
    }
}

fn sqlite_value_to_json(value: rusqlite::types::Value) -> Value {
    match value {
        rusqlite::types::Value::Null => Value::Null,
        rusqlite::types::Value::Integer(n) => json!(n),
        rusqlite::types::Value::Real(f) => json!(f),
        rusqlite::types::Value::Text(s) => Value::String(s),
        rusqlite::types::Value::Blob(b) => json!(b),
    }
}

fn snapshot_db(db_path: &str) -> Value {
    let db = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let user_version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    let journal_mode: String = db.query_row("PRAGMA journal_mode", [], |row| row.get(0)).unwrap();
    let mut table_stmt = db
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    let tables: Vec<String> =
        table_stmt.query_map([], |row| row.get(0)).unwrap().collect::<Result<Vec<_>, _>>().unwrap();

    let mut schema = Map::new();
    let mut rows = Map::new();
    for table in &tables {
        let mut info_stmt = db.prepare(&format!("PRAGMA table_info({table})")).unwrap();
        let cols: Vec<Value> = info_stmt
            .query_map([], |row| {
                let mut col = Map::new();
                col.insert("cid".into(), json!(row.get::<_, i64>(0)?));
                col.insert("name".into(), json!(row.get::<_, String>(1)?));
                col.insert("type".into(), json!(row.get::<_, String>(2)?));
                col.insert("notnull".into(), json!(row.get::<_, i64>(3)?));
                let dflt: Option<String> = row.get(4)?;
                col.insert("dflt_value".into(), dflt.map_or(Value::Null, Value::String));
                col.insert("pk".into(), json!(row.get::<_, i64>(5)?));
                Ok(Value::Object(col))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let pk_cols: Vec<String> = cols
            .iter()
            .filter(|c| c["pk"].as_i64().unwrap_or(0) > 0)
            .map(|c| c["name"].as_str().unwrap().to_owned())
            .collect();
        let order_by = if pk_cols.is_empty() { "rowid".to_owned() } else { pk_cols.join(",") };
        let col_names: Vec<String> = cols.iter().map(|c| c["name"].as_str().unwrap().to_owned()).collect();
        schema.insert(table.clone(), Value::Array(cols));

        let mut row_stmt = db.prepare(&format!("SELECT * FROM {table} ORDER BY {order_by}")).unwrap();
        let table_rows: Vec<Value> = row_stmt
            .query_map([], |row| {
                let mut obj = Map::new();
                for (index, name) in col_names.iter().enumerate() {
                    let val: rusqlite::types::Value = row.get(index)?;
                    obj.insert(name.clone(), sqlite_value_to_json(val));
                }
                Ok(Value::Object(obj))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows.insert(table.clone(), Value::Array(table_rows));
    }
    json!({
        "userVersion": user_version,
        "journalMode": journal_mode,
        "tables": tables,
        "schema": Value::Object(schema),
        "rows": Value::Object(rows),
    })
}

fn decode_hex(hex: &str) -> Vec<u8> {
    hex.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let hi = (pair[0] as char).to_digit(16).unwrap() as u8;
            let lo = (pair[1] as char).to_digit(16).unwrap() as u8;
            (hi << 4) | lo
        })
        .collect()
}

#[test]
fn oracle_old_databases_and_damaged_file() {
    run(async {
        let fixture: Value =
            serde_json::from_str(include_str!("../fixtures/bridge-db.json")).expect("parse bridge-db.json");
        let cases = fixture["cases"].as_array().unwrap();
        assert!(!cases.is_empty());

        for case in cases {
            let name = case["name"].as_str().unwrap();
            let thread_id = case["threadId"].as_str().unwrap();
            let root = temporary(&format!("asb-db-{name}-"));
            let root_str = text(root.path());
            let state_dir = format!("{root_str}/state");
            let config_dir = format!("{root_str}/config");
            make_dir(&state_dir);
            make_dir(&config_dir);
            let db_path = format!("{state_dir}/{thread_id}.sqlite");

            if let Some(sql) = case["setupSql"].as_str() {
                let seed = Connection::open(&db_path).unwrap();
                seed.execute_batch(sql).unwrap();
                drop(seed);
                #[cfg(unix)]
                asb_core::safe_file::set_mode(&db_path, 0o644).unwrap();
            } else if let Some(hex) = case["rawBytesHex"].as_str() {
                std::fs::write(&db_path, decode_hex(hex)).unwrap();
                #[cfg(unix)]
                asb_core::safe_file::set_mode(&db_path, 0o644).unwrap();
            }

            let expected_ok = case["ok"].as_bool().unwrap();
            let opened = Bridge::new(
                thread_id,
                &config_dir,
                &state_dir,
                &format!("{root_str}/unavailable.sock"),
                DummyHost::current(),
            );
            if expected_ok {
                let bridge = opened.unwrap_or_else(|err| panic!("{name}: expected Ok, got {err}"));
                #[cfg(unix)]
                {
                    let info = std::fs::metadata(&db_path).unwrap();
                    let mode = asb_core::safe_file::mode(&info) & 0o777;
                    assert_eq!(mode, case["mode"].as_u64().unwrap() as u32, "{name}: file mode");
                    for suffix in ["-wal", "-shm"] {
                        let side = format!("{db_path}{suffix}");
                        if let Ok(side_info) = std::fs::metadata(&side) {
                            assert_eq!(asb_core::safe_file::mode(&side_info) & 0o077, 0, "{name}: {suffix} mode");
                        }
                    }
                }
                bridge.close().await.unwrap();
                let got = snapshot_db(&db_path);
                assert_eq!(got, case["snapshot"], "{name}: database snapshot mismatch");
            } else {
                let err = match opened {
                    Ok(_) => panic!("{name}: expected Err, got Ok"),
                    Err(err) => err.to_string(),
                };
                assert_eq!(err, case["error"].as_str().unwrap(), "{name}: error mismatch");
                assert!(!err.contains(" in "), "{name}: SQL leaked into error: {err}");
            }
        }
    });
}

#[test]
fn a_new_bridge_waits_for_a_short_lock_on_its_state_database() {
    run(async {
        let root = temporary("asb-lock-short-");
        let root_str = text(root.path());
        let state_dir = format!("{root_str}/state");
        let config_dir = format!("{root_str}/config");
        make_dir(&state_dir);
        make_dir(&config_dir);
        let thread_id = random_uuid();
        let db_path = format!("{state_dir}/{thread_id}.sqlite");

        let ready = Arc::new(Barrier::new(2));
        let holder_ready = Arc::clone(&ready);
        let holder_path = db_path.clone();
        let holder = std::thread::spawn(move || {
            let db = Connection::open(&holder_path).unwrap();
            db.execute_batch("BEGIN EXCLUSIVE").unwrap();
            holder_ready.wait();
            std::thread::sleep(Duration::from_millis(150));
            db.execute_batch("COMMIT").unwrap();
        });
        ready.wait();

        let bridge = Bridge::new(
            &thread_id,
            &config_dir,
            &state_dir,
            &format!("{root_str}/unavailable.sock"),
            DummyHost::current(),
        )
        .unwrap();
        bridge.close().await.unwrap();
        holder.join().unwrap();
    });
}

#[test]
fn a_new_bridge_times_out_after_five_seconds_on_a_locked_database_with_sqlite_message() {
    run(async {
        let root = temporary("asb-lock-long-");
        let root_str = text(root.path());
        let state_dir = format!("{root_str}/state");
        let config_dir = format!("{root_str}/config");
        make_dir(&state_dir);
        make_dir(&config_dir);
        let thread_id = random_uuid();
        let db_path = format!("{state_dir}/{thread_id}.sqlite");

        let ready = Arc::new(Barrier::new(2));
        let done = Arc::new(Barrier::new(2));
        let holder_ready = Arc::clone(&ready);
        let holder_done = Arc::clone(&done);
        let holder_path = db_path.clone();
        let holder = std::thread::spawn(move || {
            let db = Connection::open(&holder_path).unwrap();
            db.execute_batch("BEGIN EXCLUSIVE").unwrap();
            holder_ready.wait();
            holder_done.wait();
            db.execute_batch("COMMIT").unwrap();
        });
        ready.wait();

        let started = Instant::now();
        let err = match Bridge::new(
            &thread_id,
            &config_dir,
            &state_dir,
            &format!("{root_str}/unavailable.sock"),
            DummyHost::current(),
        ) {
            Ok(_) => panic!("expected lock timeout"),
            Err(err) => err.to_string(),
        };
        let elapsed = started.elapsed();
        done.wait();
        holder.join().unwrap();

        assert!(elapsed >= Duration::from_millis(4500), "waited too briefly: {elapsed:?}");
        assert_eq!(err, "database is locked");
        assert!(!err.contains(" in "), "SQL leaked into error: {err}");
    });
}

#[test]
fn exclusive_queue_preserves_fifo_order_and_completes_dropped_futures_before_close() {
    run(async {
        let root = temporary("asb-exclusive-");
        let root_str = text(root.path());
        let state_dir = format!("{root_str}/state");
        let config_dir = format!("{root_str}/config");
        make_dir(&state_dir);
        make_dir(&config_dir);
        let thread_id = random_uuid();
        let bridge = Bridge::new(
            &thread_id,
            &config_dir,
            &state_dir,
            &format!("{root_str}/unavailable.sock"),
            DummyHost::current(),
        )
        .unwrap();

        let events = Rc::new(RefCell::new(Vec::<String>::new()));
        let mut futures = Vec::new();
        for index in 1..=5 {
            let log = Rc::clone(&events);
            futures.push(bridge.exclusive(async move {
                log.borrow_mut().push(format!("start-{index}"));
                tokio::time::sleep(Duration::from_millis(15)).await;
                log.borrow_mut().push(format!("end-{index}"));
                index
            }));
        }
        // Drop the 2nd caller future immediately; its task must still run in order before task 3.
        let mut iter = futures.into_iter();
        let f1 = iter.next().unwrap();
        let f2 = iter.next().unwrap();
        let f3 = iter.next().unwrap();
        let f4 = iter.next().unwrap();
        let f5 = iter.next().unwrap();
        drop(f2);

        assert_eq!(f1.await, 1);
        assert_eq!(f3.await, 3);
        drop(f4);
        drop(f5);
        // close() waits for all queued exclusive tasks (including dropped f4 and f5) before closing DB.
        bridge.close().await.unwrap();

        let expected: Vec<String> = (1..=5).flat_map(|i| [format!("start-{i}"), format!("end-{i}")]).collect();
        assert_eq!(*events.borrow(), expected);
    });
}

#[cfg(unix)]
#[test]
fn bridge_lifecycle_start_close_sessions_and_targets() {
    run(async {
        let root = temporary("asb-life-");
        let root_str = text(root.path());
        let state_dir = format!("{root_str}/state");
        let config_dir = format!("{root_str}/config");
        let sock_dir = format!("{root_str}/s");
        make_dir(&state_dir);
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&sock_dir);

        // Invalid thread_id fails with exact zod error.
        let bad_id = match Bridge::new(
            "not-a-uuid",
            &config_dir,
            &state_dir,
            &format!("{root_str}/unavailable.sock"),
            DummyHost::current(),
        ) {
            Ok(_) => panic!("invalid uuid must fail"),
            Err(err) => err.to_string(),
        };
        assert!(bad_id.contains("Invalid UUID"), "{bad_id}");

        let thread_id = random_uuid();
        let ipc_path = format!("{root_str}/unavailable.sock");
        let bridge = Bridge::new(&thread_id, &config_dir, &state_dir, &ipc_path, DummyHost::current()).unwrap();

        // Default target falls back to ipc_path; set_target persists and validates.
        assert_eq!(bridge.target().unwrap(), Target { kind: "desktop".into(), path: ipc_path.clone() });
        bridge.set_target(&Target { kind: "app-server".into(), path: "/tmp/app.sock".into() }).unwrap();
        assert_eq!(bridge.target().unwrap(), Target { kind: "app-server".into(), path: "/tmp/app.sock".into() });
        assert!(bridge.set_target(&Target { kind: "other".into(), path: "/tmp/x".into() }).is_err());

        // Invalid generation fails with zod error.
        assert!(
            bridge.start(&sock_dir, &root_str, Some("bad-gen")).await.unwrap_err().to_string().contains("Invalid UUID")
        );

        // begin_session + begin_session(Some(expected)) + end_session.
        let gen1 = bridge.begin_session(None).unwrap().unwrap();
        let info = bridge.session().unwrap().unwrap();
        assert_eq!(info.generation, gen1);
        assert_eq!(info.active, 1);
        assert_eq!(info.pid, None);
        assert_eq!(bridge.begin_session(Some(&random_uuid())).unwrap(), None);
        let gen2 = bridge.begin_session(Some(&gen1)).unwrap().unwrap();
        assert_ne!(gen2, gen1);

        // Seed a dead-receiver submitting row and verify start flips it to unknown with awaiting_input=0.
        let db = Connection::open(format!("{state_dir}/{thread_id}.sqlite")).unwrap();
        let sub_id = random_uuid();
        db.execute(
            "INSERT INTO messages (id,peer_id,direction,text,status,awaiting_input,desktop_input_id) \
             VALUES (?,?,'in','x','submitting',1,?)",
            rusqlite::params![&sub_id, random_uuid(), &sub_id],
        )
        .unwrap();

        // Start with stale generation is refused.
        let err = bridge.start(&sock_dir, &root_str, Some(&gen1)).await.unwrap_err().to_string();
        assert_eq!(err, "Session ended or was replaced before receiver startup");

        // Start with current generation succeeds, claims receiver, writes hop_token and registry row.
        bridge.start(&sock_dir, &root_str, Some(&gen2)).await.unwrap();
        let info = bridge.session().unwrap().unwrap();
        assert_eq!(info.pid, Some(i64::from(std::process::id())));
        let (sub_status, sub_awaiting): (String, i64) = db
            .query_row("SELECT status,awaiting_input FROM messages WHERE id=?", [&sub_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((sub_status.as_str(), sub_awaiting), ("unknown", 0));
        let hop: Option<String> =
            db.query_row("SELECT hop_token FROM runtime WHERE singleton=1", [], |r| r.get(0)).unwrap();
        assert_eq!(hop.as_deref().map(str::len), Some(24));

        // Second Bridge cannot start while receiver is alive.
        let second = Bridge::new(&thread_id, &config_dir, &state_dir, &ipc_path, DummyHost::current()).unwrap();
        assert_eq!(
            second.start(&sock_dir, &root_str, None).await.unwrap_err().to_string(),
            "Receiver is already starting or running"
        );
        second.close().await.unwrap();

        // Runtime updates and set_waits persist.
        if let Some(fut) = bridge.update_runtime(&Runtime::with_approval("busy", "prompting", true), false).unwrap() {
            fut.await;
        }
        bridge.set_waits(Waits { approvals: 2, questions: 1, approval_at: Some(100), question_at: Some(200) }).unwrap();
        let waits: (i64, i64, Option<i64>, Option<i64>) = db
            .query_row("SELECT approvals,questions,approval_at,question_at FROM runtime WHERE singleton=1", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!(waits, (2, 1, Some(100), Some(200)));

        // Close still removes the inbox socket even if the registry file was already removed.
        let reply_addr = bridge.status().unwrap().get("replyAddress").unwrap().to_value();
        let sock_file = socket_path(reply_addr.as_str().unwrap()).unwrap();
        assert!(std::path::Path::new(&sock_file).exists());
        std::fs::remove_file(format!("{config_dir}/sessions/{}.json", std::process::id())).unwrap();

        let ended = bridge.end_session().unwrap();
        assert_eq!(ended.map(|r| r.pid), Some(i64::from(std::process::id())));
        bridge.close().await.unwrap();
        // Idempotent second close.
        bridge.close().await.unwrap();
        assert!(!std::path::Path::new(&sock_file).exists());
        assert!(peers(&config_dir).unwrap().is_empty());

        // EPERM foreign PID test (PID 1 belongs to root on normal Linux systems).
        if pid_error(1).as_deref() == Some("EPERM") && std::path::Path::new("/proc/1/stat").exists() {
            let third = Bridge::new(&thread_id, &config_dir, &state_dir, &ipc_path, DummyHost::current()).unwrap();
            db.execute("INSERT INTO receiver VALUES (1,1,'a previous process with this PID')", []).unwrap();
            let gen3 = third.begin_session(None).unwrap().unwrap();
            third.start(&sock_dir, &root_str, Some(&gen3)).await.unwrap();
            let pid: i64 = db.query_row("SELECT pid FROM receiver WHERE singleton=1", [], |r| r.get(0)).unwrap();
            assert_eq!(pid as u32, std::process::id());
            third.close().await.unwrap();
        }
    });
}

#[test]
#[ignore = "needs Bun and ASB_BASELINE"]
fn rust_created_database_opens_and_operates_in_baseline_bridge() {
    run(async {
        let baseline = std::env::var("ASB_BASELINE").expect("set ASB_BASELINE");
        let root = temporary("asb-db-bidi-");
        let root_str = text(root.path());
        let state_dir = format!("{root_str}/state");
        let config_dir = format!("{root_str}/config");
        let sock_dir = format!("{root_str}/s");
        make_dir(&state_dir);
        make_dir(&format!("{config_dir}/sessions"));
        make_dir(&sock_dir);
        let thread_id = random_uuid();
        let ipc_path = format!("{root_str}/unavailable.sock");
        let db_path = format!("{state_dir}/{thread_id}.sqlite");

        // 1. Create and populate the DB with Rust Bridge (including start/set_policy/close).
        let bridge = Bridge::new(&thread_id, &config_dir, &state_dir, &ipc_path, DummyHost::current()).unwrap();
        let gen0 = bridge.begin_session(None).unwrap().unwrap();
        bridge.start(&sock_dir, &root_str, Some(&gen0)).await.unwrap();
        bridge.set_target(&Target { kind: "app-server".into(), path: "/tmp/bidi.sock".into() }).unwrap();
        if let Some(fut) = bridge.update_runtime(&Runtime::new("idle", "prompting"), false).unwrap() {
            fut.await;
        }
        bridge.set_policy(Policy::Hold).await.unwrap();
        bridge.close().await.unwrap();
        let rust_snapshot = snapshot_db(&db_path);

        // 2. Open the exact same DB with Bun 1.26.0 Bridge, start/exercise/close, and verify schema stays identical.
        let script = format!(
            r#"
            import path from 'node:path';
            const {{ Bridge }} = await import(path.resolve({baseline:?}, 'bridge/src/bridge.ts'));
            const bridge = new Bridge({thread_id:?}, {config_dir:?}, {state_dir:?}, {ipc_path:?});
            const status = bridge.status();
            const target = bridge.target();
            await bridge.start({sock_dir:?}, {root_str:?}, bridge.beginSession());
            await bridge.setPolicy('accept');
            bridge.updateRuntime({{ status: 'busy', mode: 'bypass' }});
            const nextStatus = bridge.status();
            await bridge.close();
            process.stdout.write(JSON.stringify({{ status, target, nextStatus }}) + '\n');
            "#
        );
        let mut command = Command::new("bun");
        command
            .args(["-e", &script])
            .env("HOME", &root_str)
            .env("XDG_STATE_HOME", &state_dir)
            .env("XDG_RUNTIME_DIR", &root_str)
            .env("CLAUDE_CONFIG_DIR", &config_dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output =
            start_with(&mut command, Command::as_std_mut, Command::spawn).unwrap().wait_with_output().await.unwrap();
        assert!(output.status.success(), "bun failed: {}", String::from_utf8_lossy(&output.stderr));
        let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(parsed["target"], json!({ "kind": "app-server", "path": "/tmp/bidi.sock" }));
        assert_eq!(parsed["status"]["inboundPolicy"], "hold");
        assert_eq!(parsed["nextStatus"]["inboundPolicy"], "accept");
        assert_eq!(parsed["nextStatus"]["runtime"]["status"], "busy");
        assert_eq!(parsed["nextStatus"]["runtime"]["mode"], "bypass");

        // 3. Re-open with Rust Bridge and verify identical schema and values.
        let after_bun = snapshot_db(&db_path);
        assert_eq!(rust_snapshot["tables"], after_bun["tables"]);
        assert_eq!(rust_snapshot["schema"], after_bun["schema"]);
        assert_eq!(rust_snapshot["userVersion"], after_bun["userVersion"]);

        let reopened = Bridge::new(&thread_id, &config_dir, &state_dir, &ipc_path, DummyHost::current()).unwrap();
        assert_eq!(reopened.policy().unwrap(), Policy::Accept);
        assert_eq!(reopened.runtime().unwrap().status, "busy");
        assert_eq!(reopened.runtime().unwrap().mode, "bypass");
        let keys: BTreeMap<String, Value> = serde_json::from_value(reopened.status().unwrap().to_value()).unwrap();
        assert_eq!(keys["inboundPolicy"], "accept");
        reopened.close().await.unwrap();
    });
}

/// No baseline test. It runs on each system: named pipes with a token on Windows, sockets elsewhere.
#[test]
fn two_receivers_exchange_messages_on_each_system() {
    run(async {
        let root = temporary("asb-pair-");
        let root_str = text(root.path());
        let (config_dir, state_dir, sock_dir) =
            (format!("{root_str}/config"), format!("{root_str}/state"), format!("{root_str}/s"));
        for folder in [&format!("{config_dir}/sessions"), &state_dir, &sock_dir] {
            make_dir(folder);
        }
        let codex_home = format!("{root_str}/codex");
        let test_env = env(&[("HOME", &root_str), ("USERPROFILE", &root_str), ("CODEX_HOME", &codex_home)]);
        // Each registry row needs its own living PID.
        let own_env = std::env::vars().collect();
        let placeholder = spawn_placeholder(&placeholder_command(Platform::CURRENT, &own_env), &own_env).unwrap();
        let hosts = [DummyHost::current(), Rc::new(DummyHost { pid: placeholder.id().unwrap() })];
        let mut pair = Vec::new();
        for host in hosts {
            let id = random_uuid();
            let bridge = Bridge::with_env(&id, &config_dir, &state_dir, "", host, test_env.clone()).unwrap();
            // Windows inboxes are named pipes, so there is no socket folder.
            bridge.start(if cfg!(windows) { "" } else { &sock_dir }, &root_str, None).await.unwrap();
            pair.push((id, bridge));
        }
        for (from, to) in [(0, 1), (1, 0)] {
            let sent = pair[from].1.send_message(&pair[to].0, Some(&"hello".into()), false).await.unwrap();
            assert_eq!(sent.to_lossless().to_value()["status"], "socket-written");
            let db = Connection::open(format!("{state_dir}/{}.sqlite", pair[to].0)).unwrap();
            until(|| {
                let sql = "SELECT peer_id FROM messages WHERE direction='in' AND status='started'";
                db.query_row(sql, [], |row| row.get::<_, String>(0)).ok().filter(|peer| *peer == pair[from].0)
            })
            .await;
        }
        for (_, bridge) in &pair {
            bridge.close().await.unwrap();
        }
        for folder in [format!("{config_dir}/sessions"), sock_dir] {
            assert_eq!(asb_core::folder::read_dir_sorted(&folder).unwrap().len(), 0, "a file stays in {folder}");
        }
    });
}
