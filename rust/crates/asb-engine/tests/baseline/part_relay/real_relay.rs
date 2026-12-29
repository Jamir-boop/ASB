//! One run with the real Rust relay program (`asb bridge-process relay`) in a temporary home: its start line, the peer list, a deliver to a
//! made-up session of this process, a kill, and the stop. Build `asb` first (`cargo build -p asb`) or set `ASB_BIN`, then run:
//! `cargo test -p asb-engine --test baseline real_relay -- --ignored`.

use asb_core::process::process_start;
use tokio::io::AsyncBufReadExt as _;
use tokio::net::UnixListener;

use super::*;

type Signal = Rc<dyn Fn(EndSignal)>;

/// Finds the built `asb` binary (`ASB_BIN` or sibling `asb` in the Cargo target profile directory).
fn asb_binary() -> String {
    if let Ok(path) = std::env::var("ASB_BIN")
        && !path.is_empty()
    {
        return path;
    }
    let exe = asb_core::program::own_program().expect("own_program");
    let mut cur = exe.parent();
    while let Some(dir) = cur {
        let candidate = dir.join("asb");
        if candidate.is_file() {
            return candidate.to_str().unwrap().to_owned();
        }
        cur = dir.parent();
    }
    panic!("built `asb` binary not found; run `cargo build -p asb` or set ASB_BIN");
}

#[test]
#[ignore = "needs built `asb` binary"]
fn the_real_relay_program_starts_delivers_starts_again_after_a_kill_and_stops() {
    run(async {
        let world = World::new(&[B]);
        let (home, runtime) = (world.at("home/.claude"), world.at("run"));
        for folder in [&*home, &format!("{home}/sessions"), &runtime] {
            fs::create_dir_all(folder).unwrap();
            set_mode(folder, 0o700).unwrap();
        }
        // The session of this process, which gets the frames of the relay.
        let pid = std::process::id();
        let socket = format!("{runtime}/{pid}.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        set_mode(&socket, 0o600).unwrap();
        let record = json!({ "pid": pid, "sessionId": ID, "cwd": "", "name": "made-up-task", "startedAt": 1, "procStart": process_start(pid),
            "peerProtocol": 1, "kind": "interactive", "entrypoint": "cli", "messagingSocketPath": socket, "status": "idle", "statusUpdatedAt": 1,
            "peerFeatures": [] });
        let file = format!("{home}/sessions/{pid}.json");
        fs::write(&file, record.to_string()).unwrap();
        set_mode(&file, 0o600).unwrap();
        let frames: Rc<RefCell<Vec<Value>>> = Rc::default();
        let kept = frames.clone();
        spawn_local(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let kept = kept.clone();
                spawn_local(async move {
                    let mut lines = tokio::io::BufReader::new(stream).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        kept.borrow_mut().push(js::parse(&line).unwrap());
                    }
                });
            }
        });

        // The loopback routes of the engine.
        let engine = FakeRelay::new(&[("GET /api/relay/remote-peers", 200, json!({ "peers": [] }))]).await;
        let signals: Rc<RefCell<Vec<Signal>>> = Rc::default();
        let started = signals.clone();
        let path = std::env::var("PATH").unwrap();
        let base = world.options(|_| ChildPlan::silent());
        let options = RelayOptions {
            engine: RelayEngine {
                port: engine.port,
                root: concat!(env!("CARGO_MANIFEST_DIR"), "/../../..").into(),
                ..base.engine
            },
            env: env(&[("PATH", &path), ("HOME", &world.at("home")), ("XDG_RUNTIME_DIR", &runtime)]),
            first_line_ms: 10_000,
            stop_ms: 5_000,
            start: Box::new(move |command| {
                assert_eq!(command.args, ["bridge-process", "relay"]);
                assert!(command.args.iter().all(|arg| !arg.contains(&"d".repeat(64))), "no token in the arguments");
                let real = RelayCommand { program: asb_binary(), args: command.args.clone(), env: command.env.clone() };
                let process = start_relay(&real)?;
                let signal: Signal = process.signal.into();
                started.borrow_mut().push(signal.clone());
                Ok(RelayProcess { signal: Box::new(move |kind| signal(kind)), ..process })
            }),
            ..base
        };
        let relay = RelaySupervisor::new(options);
        engine.set("GET /api/relay/homes", 200, &relay.homes(vec![]).await.unwrap().to_value());
        relay.start().await;
        assert!(relay.is_running(), "{:?}", world.logs());

        let peer = json!({ "sessionId": ID, "name": "made-up-task", "agent": "claude", "status": "idle", "remoteControl": false });
        let deliver = async |text: &str| {
            let sender = json!({ "machineId": B, "sessionId": ID2, "name": "made-up-sender", "mode": "prompting", "agent": "claude" });
            let message = json!({ "msgId": new_id(), "text": text, "hopChain": [] });
            let body = json!({ "targetSessionId": ID, "sender": sender, "message": message });
            both(relay.peer_deliver(body.into(), &pin(B)).await)
        };
        let written = json!([200, { "ok": true, "outcome": "socket-written" }]);
        assert_eq!(both(relay.peer_peers().await), json!([200, { "peers": [peer] }]));
        assert_eq!(deliver("Made-up half 1").await, written);
        until("the first frame", || !frames.borrow().is_empty()).await;
        assert!(js::stringify(&frames.take().into()).contains("Made-up half 1"));

        signals.borrow()[0](EndSignal::Kill);
        until("the next relay", || signals.borrow().len() == 2 && relay.is_running()).await;
        assert_eq!(both(relay.peer_peers().await), json!([200, { "peers": [peer] }]));
        assert_eq!(deliver("Made-up half 2").await, written);
        until("the second frame", || !frames.borrow().is_empty()).await;

        // SIGTERM: the relay takes its proxy rows and its sockets away before it ends.
        relay.stop().await;
        assert_eq!((relay.is_running(), world.logs()), (false, vec![]));
        assert_eq!(crate::support::names(format!("{home}/sessions")), [format!("{pid}.json")]);
        assert_eq!(crate::support::names(format!("{runtime}/asb/relay")), [""; 0]);
    });
}
