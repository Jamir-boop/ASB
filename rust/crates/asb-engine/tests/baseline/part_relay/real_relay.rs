//! Runs with the real relay in a temporary home: its proxy rows, its writes to made-up sessions, and its end.

use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

use asb_core::process::process_start;
use asb_engine::wake::{WakeCommand, start_claude};
use tokio::io::AsyncBufReadExt as _;
use tokio::net::UnixListener;

use super::*;

/// The folders of a machine with one Claude home.
struct Place {
    world: World,
    home: String,
    runtime: String,
}

/// A registered session of this home, whose inbox is in this test.
struct Session {
    pid: u32,
    socket: String,
    /// Its inbox reads nothing before this is true.
    reads: Arc<AtomicBool>,
    lines: Rc<RefCell<Vec<String>>>,
}

impl Place {
    fn new(members: &[&str]) -> Self {
        let world = World::new(members);
        let (home, runtime) = (world.at("home/.claude"), world.at("run"));
        for folder in [&*home, &format!("{home}/sessions"), &runtime] {
            fs::create_dir_all(folder).unwrap();
            set_mode(folder, 0o700).unwrap();
        }
        world.for_answers.set(true);
        Self { world, home, runtime }
    }

    fn session(&self, pid: u32, entrypoint: &str) -> Session {
        let socket = format!("{}/{pid}.sock", self.runtime);
        let listener = UnixListener::bind(&socket).unwrap();
        set_mode(&socket, 0o600).unwrap();
        let record = json!({ "pid": pid, "sessionId": ID, "cwd": "", "name": "made-up-task", "startedAt": 1, "procStart": process_start(pid),
            "peerProtocol": 1, "kind": "interactive", "entrypoint": entrypoint, "messagingSocketPath": socket, "status": "idle",
            "statusUpdatedAt": 1, "peerFeatures": [] });
        let file = format!("{}/sessions/{pid}.json", self.home);
        fs::write(&file, record.to_string()).unwrap();
        set_mode(&file, 0o600).unwrap();
        let session = Session { pid, socket, reads: Arc::new(AtomicBool::new(true)), lines: Rc::default() };
        let (reads, lines) = (session.reads.clone(), session.lines.clone());
        spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                until("the reader", || reads.load(Ordering::Relaxed)).await;
                let mut text = tokio::io::BufReader::new(stream).lines();
                while let Ok(Some(line)) = text.next_line().await {
                    lines.borrow_mut().push(line);
                }
            }
        });
        session
    }

    fn binding(&self, session: &Session, message_id: &str) -> Binding {
        Binding {
            registry_home: fs::canonicalize(format!("{}/sessions", self.home)).unwrap().to_str().unwrap().into(),
            runtime_session_id: ID.into(),
            pid: session.pid,
            proc_start: process_start(session.pid).unwrap(),
            messaging_socket_path: session.socket.clone(),
            msg_id: Some(message_id.into()),
            host_session_id: None,
            expires_at_ms: (js::now_ms() + 10_000) as f64,
        }
    }

    /// The options with the real relay. The engine gives it this home and one session on the machine `b`.
    fn options(&self) -> RelayOptions {
        let homes = json!({ "machineId": A, "machineName": "alpha",
            "homes": [{ "path": self.home, "remoteClaude": "auto", "hasRemoteControl": false }] });
        let peer = json!({ "machineId": B, "machineName": "beta", "online": true, "sessionId": ID2, "name": "far-task", "agent": "codex",
            "status": "idle", "remoteControl": false });
        let engine: EngineCall = Rc::new(move |path, _| {
            let answer = if path == "/api/relay/homes" { homes.clone() } else { json!({ "peers": [peer] }) };
            ready(Ok(answer.into()))
        });
        let path = std::env::var("PATH").unwrap();
        let env = env(&[("PATH", &path), ("XDG_RUNTIME_DIR", &self.runtime), ("ASB_SOURCE_TOKEN", "made-up")]);
        RelayOptions { engine, env, stop_ms: 20_000, start: Box::new(start_relay), ..self.world.options() }
    }

    /// The PIDs of the proxy rows.
    fn rows(&self) -> Vec<u32> {
        let names = crate::support::names(format!("{}/sessions", self.home));
        let record =
            |name: &String| js::parse(&fs::read_to_string(format!("{}/sessions/{name}", self.home)).ok()?).ok();
        let rows = names.iter().filter_map(record).filter(|record| record["entrypoint"] == "asb-relay");
        rows.map(|record| record["pid"].as_u64().unwrap() as u32).collect()
    }

    fn sockets(&self) -> Vec<String> {
        crate::support::names(format!("{}/asb/relay", self.runtime))
    }
}

#[test]
fn a_stop_leaves_no_row_socket_or_placeholder_and_the_next_start_in_this_process_makes_new_ones() {
    run(async {
        let place = Place::new(&[B]);
        let session = place.session(std::process::id(), "cli");
        let relay = RelaySupervisor::new(place.options());
        let mut earlier = Vec::new();
        for round in 1..=2 {
            relay.start().await;
            assert!(relay.is_running(), "{:?}", place.world.logs());
            until("the row", || place.rows().len() == 1 && place.sockets().len() == 1).await;
            let row = place.rows()[0];
            assert!(!earlier.contains(&row));
            earlier.push(row);
            let environment = fs::read_to_string(format!("/proc/{row}/environ")).unwrap();
            assert!(environment.contains("XDG_RUNTIME_DIR=") && !environment.contains("ASB_SOURCE_TOKEN"));

            let peer = json!({ "sessionId": ID, "name": "made-up-task", "agent": "claude", "status": "idle", "remoteControl": false });
            assert_eq!(both(relay.peer_peers().await), json!([200, { "peers": [peer] }]));
            let sender =
                json!({ "machineId": B, "sessionId": ID2, "name": "far-task", "mode": "prompting", "agent": "codex" });
            let text = format!("Made-up text {round}");
            let message = json!({ "msgId": new_id(), "text": text, "hopChain": [] });
            let body = json!({ "targetSessionId": ID, "sender": sender, "message": message });
            let reply = both(relay.peer_deliver(body.into(), &pin(B)).await);
            assert_eq!(reply, json!([200, { "ok": true, "outcome": "socket-written" }]));
            until("the message", || !session.lines.borrow().is_empty()).await;
            assert!(session.lines.take().concat().contains(&text));

            relay.stop().await;
            assert_eq!((relay.is_running(), place.world.logs()), (false, vec![]));
            assert_eq!((place.rows(), place.sockets()), (vec![], vec![]));
            until("the end of the placeholder", || !fs::exists(format!("/proc/{row}")).unwrap()).await;
        }
    });
}

#[test]
fn a_call_that_takes_longer_than_its_limit_is_unknown_and_the_session_still_gets_the_whole_line_once() {
    run(async {
        let place = Place::new(&[]);
        let session = Rc::new(place.session(std::process::id(), "cli"));
        // The clock jumps forward after the binding check, so the call has 100 ms left.
        let reads = Arc::new(AtomicUsize::new(usize::MAX / 2));
        let count = reads.clone();
        let now = move || js::now_ms() + if count.fetch_add(1, Ordering::Relaxed) == 2 { 7_900 } else { 0 };
        let relay = RelaySupervisor::new(RelayOptions { now: Arc::new(now), ..place.options() });
        relay.start().await;
        let bound = place.binding(&session, ID);
        place.world.binder.answers(move |_| Ok(bound.clone()));

        // More than a socket holds.
        let text = "x".repeat(900_000);
        session.reads.store(false, Ordering::Relaxed);
        reads.store(0, Ordering::Relaxed);
        let target = json!({ "sourceId": "codex", "scopeTag": SCOPE_TAG, "type": "codex", "appId": ID });
        let body = json!({ "api": 2, "target": target, "sender": with(&exact_sender(), "machineId", B), "remainingMs": 9000,
            "message": with(&exact_message(ID), "text", &*text) });
        let reply = both(relay.peer_deliver_exact(body.into(), &pin(B)).await);
        assert_eq!(reply, json!([200, { "api": 2, "msgId": ID, "outcome": "unknown" }]));
        session.reads.store(true, Ordering::Relaxed);
        until("the line", || !session.lines.borrow().is_empty()).await;
        relay.stop().await;
        let lines = session.lines.take();
        assert_eq!(lines.len(), 1);
        assert!(js::parse(&lines[0]).unwrap().to_string().contains(&text));
    });
}

#[test]
fn a_hidden_claude_that_does_not_read_its_input_does_not_stop_the_engine() {
    run(async {
        let place = Place::new(&[]);
        let script = "for i in $(seq 200); do sleep 0.1; done";
        let claude = start_claude(&WakeCommand {
            program: "/bin/sh".into(),
            args: ["-c", script, "claude", "--input-format", "stream-json"].map(str::to_owned).into(),
            cwd: "/".into(),
            env: env(&[("PATH", &std::env::var("PATH").unwrap())]),
        })
        .unwrap();
        let session = place.session(claude.pid, "sdk-cli");
        let relay = RelaySupervisor::new(place.options());
        relay.start().await;
        let sender = json!({ "machineId": A, "sessionId": ID2, "name": "user", "mode": "unknown", "agent": "phone" });
        const MESSAGES: usize = 12;
        for _ in 0..MESSAGES {
            let (id, text) = (new_id(), Lossless::from(json!("x".repeat(32_000))));
            let message = json!({ "msgId": id, "text": text.to_value(), "hopChain": [] });
            let bound = place.binding(&session, &id);
            let started = Instant::now();
            let send = relay.deliver_bound_phone(bound, sender.clone().into(), message.into(), Some(text));
            let other = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!(both(relay.peer_peers().await)[0], 200);
                started.elapsed()
            };
            let (outcome, elapsed) = tokio::join!(send, other);
            assert_eq!(outcome, Ok(checks::Outcome::Submitted));
            assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        }
        // The first ones fill its input, and the others come as peer messages.
        until("the peer messages", || !session.lines.borrow().is_empty()).await;
        assert!(session.lines.borrow().len() < MESSAGES);
        relay.stop().await;
        (claude.signal)();
        claude.exit.await;
    });
}
