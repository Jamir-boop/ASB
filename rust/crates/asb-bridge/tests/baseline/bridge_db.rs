//! The state database of a `Bridge` (locked and wrong files), its `exclusive` queue, `start`, and `close`.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use asb_bridge::bridge::{Bridge, Waits};
use asb_bridge::host::{Delivered, Delivery, DeliveryError, Host, Inputs, LatestInput, LocalFuture, Runtime, Target};
use asb_bridge::peer::{peers, socket_path};
use asb_bridge::placeholder::{placeholder_command, spawn_placeholder};
use asb_core::platform::Platform;
use asb_core::process::{pid_error, random_uuid};
use rusqlite::Connection;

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

#[test]
fn a_waiting_message_stays_when_the_database_opens_again() {
    run(async {
        let root = temporary("asb-reopen-");
        let root = text(root.path());
        let (state_dir, config_dir) = (format!("{root}/state"), format!("{root}/config"));
        make_dir(&state_dir);
        make_dir(&config_dir);
        let thread_id = random_uuid();
        let open =
            || Bridge::new(&thread_id, &config_dir, &state_dir, "/tmp/unused.sock", DummyHost::current()).unwrap();
        open().close().await.unwrap();
        let db = Connection::open(format!("{state_dir}/{thread_id}.sqlite")).unwrap();
        let id = random_uuid();
        db.execute(
            "INSERT INTO messages (id,peer_id,direction,text,status) VALUES (?,'peer','in','words','held')",
            [&id],
        )
        .unwrap();
        drop(db);
        let bridge = open();
        let held = bridge.held().unwrap();
        assert_eq!((held.len(), &held[0].id, &*held[0].text), (1, &id, "words"));
        bridge.close().await.unwrap();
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
        assert!(bad_id.contains("expected a UUID"), "{bad_id}");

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
            bridge
                .start(&sock_dir, &root_str, Some("bad-gen"))
                .await
                .unwrap_err()
                .to_string()
                .contains("expected a UUID")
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
