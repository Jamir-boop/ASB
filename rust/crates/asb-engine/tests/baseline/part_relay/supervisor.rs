//! The start, the restarts, and the end of the relay (`test/machine-relay-api.test.mjs`), with the relay halves of `test/next-step-answer.test.mjs`,
//! `test/phone-messages.test.mjs`, and `test/bridge-windows.test.mjs`.

use asb_core::memory_trim::{MALLOC_ENV, forget_malloc_env};
use asb_core::platform::Env;

use super::*;

fn lose(world: &World, change: &str) {
    match change {
        "no other member" => world.group.members.borrow_mut().clear(),
        "no bun" => fs::remove_file(world.at("bin/bun")).unwrap(),
        "no relay.js" => fs::remove_file(world.at("bridge/dist/relay.js")).unwrap(),
        "no cat in PATH" => fs::remove_file(world.at("bin/cat")).unwrap(),
        other => panic!("{other}"),
    }
}

#[test]
fn the_supervisor_starts_the_relay_only_when_every_start_condition_holds() {
    run(async {
        for change in ["no other member", "no cat in PATH"] {
            let world = World::new(&[B]);
            lose(&world, change);
            world.relay(|_| ChildPlan::port(1)).start().await;
            assert_eq!(world.starts(), 0, "{change}");
        }
        for platform in [Platform::Windows, Platform::MacOs] {
            let world = World::new(&[B]);
            let relay = RelaySupervisor::new(RelayOptions { platform, ..world.options(|_| ChildPlan::port(1)) });
            relay.start().await;
            assert_eq!(world.starts(), 0, "another platform");
        }

        let world = World::new(&[B]);
        let relay = world.relay(|_| ChildPlan::port(1));
        relay.start().await;
        assert_eq!(world.starts(), 1);
        let child = world.child(0);
        let own = asb_core::program::own_program().unwrap().to_str().unwrap();
        assert_eq!((&*child.program, &child.args), (own, &vec!["bridge-process".to_owned(), "relay".to_owned()]));
        let variables: Vec<(&str, &str)> = child.env.iter().map(|(name, value)| (&**name, &**value)).collect();
        let (path, runtime, relay_dir, token) =
            (world.at("bin"), world.at("run"), world.at("run/asb/relay"), "d".repeat(64));
        let wanted = [
            ("PATH", &*path),
            ("XDG_RUNTIME_DIR", &*runtime),
            ("BUN_JSC_numberOfGCMarkers", "1"),
            ("ASB_ENGINE_URL", "http://127.0.0.1:4659"),
            ("ASB_SOURCE_TOKEN", &*token),
            ("ASB_RELAY_DIR", &*relay_dir),
        ];
        assert_eq!(variables, wanted);
        assert!(relay.is_running());
        // The condition ends: SIGTERM, then SIGKILL when the relay does not exit.
        world.group.members.borrow_mut().clear();
        relay.check().await;
        assert_eq!(*child.signals.borrow(), [EndSignal::Term]);
        assert!(!relay.is_running());
        assert!(!child.has_input_ended.get() || child.exit.borrow().is_none());

        let world = World::new(&[B]);
        let relay = world.relay(|_| ChildPlan { ignores_term: true, ..ChildPlan::port(1) });
        relay.start().await;
        relay.stop().await;
        assert_eq!(*world.child(0).signals.borrow(), [EndSignal::Term, EndSignal::Kill]);
    });
}

/// The engine start sets the glibc settings for the engine only and removes them from its environment before it starts the relay.
#[test]
fn the_relay_gets_the_engine_environment_without_the_glibc_settings_of_the_engine_start() {
    run(async {
        let world = World::new(&[B]);
        let mut options = world.options(|_| ChildPlan::port(1));
        options.env.extend(env(&MALLOC_ENV));
        options.env.insert("MALLOC_CHECK_".into(), "3".into());
        forget_malloc_env(&mut options.env);
        RelaySupervisor::new(options).start().await;
        assert_eq!(world.starts(), 1);
        let child = world.child(0);
        let names: Vec<&String> = child.env.keys().filter(|name| name.starts_with("MALLOC_")).collect();
        assert_eq!(names, ["MALLOC_CHECK_"]);
    });
}

/// A machine with a HOME and no Bun on PATH.
fn no_bun_world() -> World {
    let world = World::new(&[B]);
    lose(&world, "no bun");
    world
}

fn bun_relay(world: &World) -> RelaySupervisor {
    let mut options = world.options(|_| ChildPlan::port(1));
    options.env.insert("HOME".into(), world.at("home"));
    RelaySupervisor::new(options)
}

#[test]
fn the_supervisor_runs_own_binary_without_bun_and_never_reports_no_bun() {
    run(async {
        let world = no_bun_world();
        lose(&world, "no relay.js");
        let relay = bun_relay(&world);
        relay.start().await;
        relay.check().await;
        assert_eq!(world.starts(), 1);
        let own = asb_core::program::own_program().unwrap().to_str().unwrap();
        assert_eq!(
            (&*world.child(0).program, &world.child(0).args),
            (own, &vec!["bridge-process".to_owned(), "relay".to_owned()])
        );
        assert_eq!(relay.status(), RelayStatus::Running);
        assert_eq!(text_of(&relay.status().to_json()), r#"{"state":"running"}"#);
        assert!(world.logs().is_empty());

        // Windows also starts the own binary when findstr.exe exists and Bun is absent (R-16).
        let world = World::new(&[B]);
        fs::write(world.at("findstr.exe"), "").unwrap();
        let windows = RelayOptions {
            platform: Platform::Windows,
            env: env(&[("PATH", &world.at("empty")), ("USERPROFILE", r"C:\Users\a"), ("LOCALAPPDATA", &world.at(""))]),
            cat_path: world.at("findstr.exe"),
            ..world.options(|_| ChildPlan::port(1))
        };
        let win_relay = RelaySupervisor::new(windows);
        win_relay.start().await;
        assert_eq!(world.starts(), 1);
        assert!(world.logs().is_empty());
        assert_eq!(win_relay.status(), RelayStatus::Running);

        let findstr = |root: &[(&str, &str)]| findstr(&env(root));
        assert_eq!(findstr(&[]), r"C:\Windows\System32\findstr.exe");
        assert_eq!(findstr(&[("SystemRoot", r"D:\Win")]), r"D:\Win\System32\findstr.exe");
    });
}

#[test]
fn a_missing_placeholder_or_member_leaves_the_relay_not_running() {
    run(async {
        for change in ["no other member", "no cat in PATH"] {
            let world = no_bun_world();
            lose(&world, change);
            let relay = bun_relay(&world);
            relay.start().await;
            relay.check().await;
            assert_eq!((world.logs(), relay.status()), (vec![], RelayStatus::NotRunning), "{change}");
        }
    });
}

#[test]
fn a_wrong_first_line_or_a_crash_restarts_the_relay_at_most_5_times_in_10_minutes() {
    run(async {
        let lines = [
            format!(r#"{{"port":0,"token":"{}"}}"#, token()),
            format!(r#"{{"port":65536,"token":"{}"}}"#, token()),
            format!(r#"{{"port":1,"token":"{}","x":1}}"#, token()),
            r#"{"port":1,"token":"short"}"#.into(),
            "not json".into(),
            "x".repeat(5000),
        ];
        let plans = lines.into_iter().map(ChildPlan::line).chain([ChildPlan::silent()]);
        for plan in plans {
            let world = World::new(&[B]);
            let first = plan.clone();
            let relay = world.relay(move |index| if index == 0 { first.clone() } else { ChildPlan::port(1) });
            relay.start().await;
            until("the second relay", || relay.is_running()).await;
            assert_eq!(
                (world.starts(), &*world.child(0).signals.borrow()),
                (2, &vec![EndSignal::Kill]),
                "{:?}",
                plan.line
            );
        }

        let world = World::new(&[B]);
        let relay = world.relay(|_| ChildPlan { exit_code: Some(1), ..ChildPlan::port(1) });
        relay.start().await;
        until("the last restart", || world.logs().len() == 1).await;
        settle().await;
        assert_eq!(
            (world.starts(), world.logs(), relay.status()),
            (6, vec![RELAY_STOPPED.into()], RelayStatus::Stopped)
        );
        assert_eq!(RELAY_STOPPED, format!("ASB: the message relay stopped after {RELAY_LIMIT}."));
        relay.check().await;
        assert_eq!(world.starts(), 6);
        // The condition goes false and true again: the relay may start again.
        let states = world.group.members.take();
        relay.check().await;
        world.group.members.replace(states);
        relay.check().await;
        assert_eq!(world.starts(), 7);
        relay.stop().await;

        // A clean exit is not a crash.
        let world = World::new(&[B]);
        let relay = world.relay(|_| ChildPlan { exit_code: Some(0), ..ChildPlan::port(1) });
        relay.start().await;
        until("the exit", || !relay.is_running()).await;
        settle().await;
        assert_eq!(world.starts(), 1);
    });
}

#[test]
fn restarts_older_than_10_minutes_do_not_count() {
    run(async {
        let world = World::new(&[B]);
        let relay = world.relay(|_| ChildPlan::port(1));
        relay.start().await;
        for number in 1..=12 {
            world.child(number - 1).finish(Some(1));
            until("the restart", || relay.is_running() && world.starts() == number + 1).await;
            world.advance(120_000);
        }
        assert!(world.logs().is_empty());
    });
}

#[test]
fn a_relay_that_cannot_start_counts_as_a_crash_and_an_unknown_error_only_ends_the_check() {
    run(async {
        const CHECK_FAILED: &str = "ASB cannot check the message relay.";
        // With no free file handle the check fails too, each time.
        let no_handle = [&[CHECK_FAILED; 6][..], &[RELAY_STOPPED]].concat();
        for (code, starts, logs) in [
            (libc::EACCES, 6, vec![RELAY_STOPPED]),
            (libc::EMFILE, 6, no_handle.clone()),
            (libc::ENFILE, 6, no_handle),
            (libc::ENOMEM, 1, vec![CHECK_FAILED]),
        ] {
            let world = World::new(&[B]);
            let count = Rc::new(Cell::new(0));
            let own = count.clone();
            let start = move |_: &RelayCommand| {
                own.set(own.get() + 1);
                Err(io::Error::from_raw_os_error(code))
            };
            let options = RelayOptions { start: Box::new(start), ..world.options(|_| ChildPlan::silent()) };
            RelaySupervisor::new(options).start().await;
            until("the log lines", || world.logs().len() == logs.len()).await;
            settle().await;
            assert_eq!((count.get(), world.logs()), (starts, logs.iter().map(|line| (*line).to_owned()).collect()));
        }
    });
}

/// 1.26.0 starts a relay here, and nobody ends it (`src/machine-relay.mjs:371-379`, `:462-467`).
#[test]
fn a_stop_during_a_check_starts_no_relay() {
    run(async {
        let world = World::new(&[B]);
        let relay = world.relay(|_| ChildPlan::port(1));
        let start = relay.start();
        settle().await;
        let stop = relay.stop();
        start.await;
        stop.await;
        settle().await;
        assert!(!relay.is_running());
        for child in &*world.children.borrow() {
            assert_eq!(*child.signals.borrow(), [EndSignal::Term]);
        }
    });
}

#[test]
fn a_later_output_of_the_relay_is_read_and_thrown_away() {
    run(async {
        let world = World::new(&[B]);
        let relay = world.relay(|_| ChildPlan::port(1));
        relay.start().await;
        let child = world.child(0);
        until("the output", || child.output.borrow().is_some()).await;
        let mut output = child.output.take().unwrap();
        let write = async {
            for _ in 0..40 {
                output.write_all(&[b'x'; 64 * 1024]).await.unwrap();
            }
        };
        tokio::time::timeout(Duration::from_secs(5), write).await.expect("a pipe that does not fill");
        assert!(relay.is_running());
    });
}

// `test/next-step-answer.test.mjs` and `test/phone-messages.test.mjs`. The switches themselves belong to the engine.
#[test]
fn the_relay_starts_with_no_member_while_answers_are_ready_and_a_desktop_source_is_on_and_drops_a_phone_receipt() {
    run(async {
        let world = World::new(&[]);
        let relay = world.relay(|_| ChildPlan::port(1));
        relay.start().await;
        assert_eq!(world.starts(), 0, "no relay with the switch off");
        world.for_answers.set(true);
        relay.check().await;
        assert_eq!(world.starts(), 1, "the relay starts for answers");
        assert!(relay.is_running());
        world.for_answers.set(false);
        relay.check().await;
        assert!(!relay.is_running());
        // A receipt of a phone answer names this machine: there is no member, so nothing goes out and nothing is logged.
        let mut receipt = receipt_of(ID, json!({}));
        receipt.as_object_mut().unwrap().remove("api");
        let receipt = with(&receipt, "machineId", A);
        let reply = relay.send_receipt(receipt.into(), |_, _| panic!("no drop")).await;
        assert_eq!(both(reply), json!([200, { "sent": false }]));
        assert!(world.logs().is_empty());
    });
}

#[test]
fn the_relay_sends_one_bound_phone_message_through_deliver_bound_on_its_own_loopback_server() {
    run(async {
        let server = FakeRelay::new(&[("POST /deliver-bound", 200, json!({ "outcome": "submitted" }))]).await;
        let world = World::new(&[]);
        world.for_answers.set(true);
        let relay = world.started(&server).await;
        let mut bound = binding(ID, 5);
        bound.host_session_id = Some(format!("local_{ID2}"));
        let sender = json!({ "machineId": A, "sessionId": ID, "name": "user", "mode": "unknown", "agent": "phone" });
        let message = json!({ "msgId": ID, "text": "Go on", "hopChain": [] });
        let send = |input: Option<Value>| {
            relay.deliver_bound_phone(
                bound.clone(),
                sender.clone().into(),
                message.clone().into(),
                input.map(Lossless::from),
            )
        };
        assert_eq!(send(None).await, Ok(checks::Outcome::Submitted));
        let call = server.last();
        assert_eq!((&*call.path, &*call.authorization), ("/deliver-bound", &*format!("Bearer {}", token())));
        let wanted = json!({ "binding": { "registryHome": "/synthetic/sessions", "runtimeSessionId": ID, "pid": 5, "procStart": "50",
            "messagingSocketPath": "/synthetic/5.sock", "msgId": ID, "hostSessionId": format!("local_{ID2}"), "expiresAtMs": 5 },
            "sender": sender, "message": message });
        assert_eq!(call.body, js::stringify(&wanted));
        send(Some(json!({ "requestId": "x" }))).await.unwrap();
        assert_eq!(server.last().body, js::stringify(&with(&wanted, "phoneInput", json!({ "requestId": "x" }))));
        // A message with another ID: the relay refuses it as target-changed.
        server.set("POST /deliver-bound", 200, &json!({ "outcome": "not-sent", "reason": "target-changed" }));
        assert_eq!(send(None).await, Ok(checks::Outcome::NotSent("target-changed")));
        // A relay that is not running: the route maps the error to the relay reply.
        relay.stop().await;
        let error = send(None).await.unwrap_err();
        assert_eq!((&*error.code, error.status), ("relay-unavailable", None));
    });
}

// `test/bridge-windows.test.mjs`
#[test]
fn on_windows_the_supervisor_starts_own_binary_and_stops_the_relay_by_ending_its_stdin() {
    run(async {
        let own = asb_core::program::own_program().unwrap().to_str().unwrap();
        for ends_with_input in [true, false] {
            let world = World::new(&[B]);
            fs::write(world.at("findstr.exe"), "").unwrap();
            let options = RelayOptions {
                platform: Platform::Windows,
                env: Env::from([("PATH".into(), world.at("bin")), ("LOCALAPPDATA".into(), world.root.clone())]),
                cat_path: world.at("findstr.exe"),
                ..world.options(move |_| ChildPlan { ends_with_input, ..ChildPlan::port(1) })
            };
            let relay = RelaySupervisor::new(options);
            relay.start().await;
            let child = world.child(0);
            assert_eq!((&*child.program, &child.args), (own, &vec!["bridge-process".to_owned(), "relay".to_owned()]));
            // `runtime_dir` uses Windows paths; the supervisor joins with the paths of the system it runs on.
            let runtime = asb_core::path::win32::join(&[&world.root, "asb", "run"]);
            assert_eq!(child.env["ASB_RELAY_DIR"], joined(&[&runtime, "relay"]));
            assert!(relay.is_running());
            world.group.members.borrow_mut().clear();
            relay.check().await;
            assert!(child.has_input_ended.get());
            let signals = if ends_with_input { vec![] } else { vec![EndSignal::Kill] };
            assert_eq!(*child.signals.borrow(), signals);
            assert!(!relay.is_running());
        }
    });
}

/// The start, the signals, and the exit of a real process.
#[test]
fn a_real_relay_process_gets_its_signals_and_its_input_ends_with_the_supervisor() {
    run(async {
        let script = "echo \"$ASB_X $0\"; trap 'exit 7' TERM; while read -r line; do :; done; exit 3";
        let start = || {
            let command = RelayCommand {
                program: "/bin/sh".into(),
                args: ["-c", script, "name"].map(str::to_owned).to_vec(),
                env: env(&[("ASB_X", "made-up")]),
            };
            start_relay(&command).unwrap()
        };
        let line = async |process: &mut RelayProcess| {
            let mut bytes = [0; 64];
            let count = process.output.read(&mut bytes).await.unwrap();
            String::from_utf8(bytes[..count].to_vec()).unwrap()
        };
        let mut process = start();
        assert_eq!(line(&mut process).await, "made-up name\n");
        drop(process.input);
        assert_eq!(process.exit.await, Some(3));
        (process.signal)(EndSignal::Kill);

        let mut process = start();
        line(&mut process).await;
        (process.signal)(EndSignal::Kill);
        assert_eq!(process.exit.await, None);
        let missing = RelayCommand { program: "/nonexistent/bun".into(), args: vec![], env: Env::new() };
        assert_eq!(start_relay(&missing).err().unwrap().kind(), io::ErrorKind::NotFound);
    });
}
