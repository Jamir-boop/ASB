//! The start and the end of the relay.

use asb_core::memory_trim::{MALLOC_ENV, forget_malloc_env};

use super::*;

fn lose(world: &World, change: &str) {
    match change {
        "no other member" => world.group.members.borrow_mut().clear(),
        "no cat in PATH" => fs::remove_file(world.at("bin/cat")).unwrap(),
        other => panic!("{other}"),
    }
}

#[test]
fn the_relay_starts_only_when_every_start_condition_holds() {
    run(async {
        for change in ["no other member", "no cat in PATH"] {
            let world = World::new(&[B]);
            lose(&world, change);
            let relay = world.relay();
            relay.start().await;
            relay.check().await;
            assert_eq!((world.count(), world.logs(), relay.status()), (0, vec![], RelayStatus::NotRunning), "{change}");
        }
        for platform in [Platform::Windows, Platform::MacOs] {
            let world = World::new(&[B]);
            let relay = RelaySupervisor::new(RelayOptions { platform, ..world.options() });
            relay.start().await;
            assert_eq!(world.count(), 0, "another platform");
        }

        let world = World::new(&[B]);
        let relay = world.relay();
        relay.start().await;
        relay.check().await;
        assert_eq!((world.count(), relay.status()), (1, RelayStatus::Running));
        assert_eq!(text_of(&relay.status().to_json()), r#"{"state":"running"}"#);
        let start = world.start(0);
        assert_eq!(start.relay_dir, world.at("run/asb/relay"));
        assert_eq!(start.env, env(&[("PATH", &world.at("bin")), ("XDG_RUNTIME_DIR", &world.at("run"))]));
        // The condition ends.
        let members = world.group.members.take();
        relay.check().await;
        assert!(start.is_stopped.get() && !relay.is_running());
        // Each start is a new relay.
        world.group.members.replace(members);
        relay.check().await;
        assert_eq!((world.count(), relay.is_running()), (2, true));
        relay.stop().await;
        assert!(world.start(1).is_stopped.get() && !relay.is_running());
        relay.check().await;
        assert_eq!((world.count(), world.logs()), (2, vec![]));
    });
}

/// The engine start sets the glibc settings for the engine only and removes them from its environment before it starts the relay.
#[test]
fn the_relay_gets_the_engine_environment_without_the_glibc_settings_of_the_engine_start() {
    run(async {
        let world = World::new(&[B]);
        let mut options = world.options();
        options.env.extend(env(&MALLOC_ENV));
        options.env.insert("MALLOC_CHECK_".into(), "3".into());
        forget_malloc_env(&mut options.env);
        RelaySupervisor::new(options).start().await;
        let start = world.start(0);
        let names: Vec<&String> = start.env.keys().filter(|name| name.starts_with("MALLOC_")).collect();
        assert_eq!(names, ["MALLOC_CHECK_"]);
    });
}

#[test]
fn windows_needs_only_findstr_for_the_relay() {
    run(async {
        let world = World::new(&[B]);
        fs::write(world.at("findstr.exe"), "").unwrap();
        let relay = RelaySupervisor::new(RelayOptions {
            platform: Platform::Windows,
            env: env(&[("PATH", &world.at("empty")), ("USERPROFILE", r"C:\Users\a"), ("LOCALAPPDATA", &world.at(""))]),
            cat_path: world.at("findstr.exe"),
            ..world.options()
        });
        relay.start().await;
        assert_eq!((world.count(), relay.status(), world.logs()), (1, RelayStatus::Running, vec![]));
        // `runtime_dir` uses Windows paths; the supervisor joins with the paths of the system it runs on.
        let runtime = asb_core::path::win32::join(&[&world.at(""), "asb", "run"]);
        assert_eq!(world.start(0).relay_dir, joined(&[&runtime, "relay"]));

        let findstr = |root: &[(&str, &str)]| findstr(&env(root));
        assert_eq!(findstr(&[]), r"C:\Windows\System32\findstr.exe");
        assert_eq!(findstr(&[("SystemRoot", r"D:\Win")]), r"D:\Win\System32\findstr.exe");
    });
}

#[test]
fn a_relay_that_cannot_start_is_in_the_log_once_until_a_good_start_and_each_check_tries_again() {
    run(async {
        let world = World::new(&[B]);
        let is_broken = Rc::new(Cell::new(true));
        let mut options = world.options();
        let (good, broken) = (options.start, is_broken.clone());
        options.start =
            Box::new(
                move |config| {
                    if broken.get() { ready(Err(io::Error::other("Made-up fault."))) } else { good(config) }
                },
            );
        let relay = RelaySupervisor::new(options);
        let line = "ASB cannot check the message relay. Made-up fault.";
        relay.start().await;
        relay.check().await;
        assert_eq!((world.logs(), relay.is_running()), (vec![line.to_owned()], false));
        is_broken.set(false);
        relay.check().await;
        assert!(relay.is_running());
        // An end that nobody wants: a later check starts the next one.
        world.start(0).end.notify_one();
        until("the end", || !relay.is_running()).await;
        is_broken.set(true);
        relay.check().await;
        assert_eq!(world.logs(), [line, line]);
        is_broken.set(false);
        relay.check().await;
        assert_eq!((relay.is_running(), world.count()), (true, 2));
    });
}

/// The start of the relay can wait 30 s for the homes.
#[test]
fn a_stop_ends_a_start_that_waits_and_no_relay_runs_after_it() {
    run(async {
        let world = World::new(&[B]);
        let has_begun = Rc::new(Cell::new(false));
        let begun = has_begun.clone();
        let start = Box::new(move |_| -> LocalFuture<io::Result<RunningRelay>> {
            begun.set(true);
            Box::pin(pending())
        });
        let relay = RelaySupervisor::new(RelayOptions { start, ..world.options() });
        let start = relay.start();
        until("the start", || has_begun.get()).await;
        let limit = Duration::from_secs(5);
        tokio::time::timeout(limit, relay.stop()).await.expect("a stop that does not wait for the homes");
        start.await;
        assert!(!relay.is_running());
        assert!(world.logs().is_empty());

        let world = World::new(&[B]);
        let relay = world.relay();
        let start = relay.start();
        let stop = relay.stop();
        start.await;
        stop.await;
        assert!(!relay.is_running());
        assert!(world.starts.borrow().iter().all(|start| start.is_stopped.get()));
    });
}

#[test]
fn the_relay_starts_with_no_member_while_answers_are_ready_and_a_desktop_source_is_on_and_drops_a_phone_receipt() {
    run(async {
        let world = World::new(&[]);
        let relay = world.relay();
        relay.start().await;
        assert_eq!(world.count(), 0, "no relay with the switch off");
        world.for_answers.set(true);
        relay.check().await;
        assert_eq!(world.count(), 1, "the relay starts for answers");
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
fn the_relay_sends_one_bound_phone_message_through_deliver_bound() {
    run(async {
        let server = FakeRelay::new(&[("/deliver-bound", 200, json!({ "outcome": "submitted" }))]);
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
        assert_eq!(call.path, "/deliver-bound");
        let wanted = json!({ "binding": { "registryHome": "/synthetic/sessions", "runtimeSessionId": ID, "pid": 5, "procStart": "50",
            "messagingSocketPath": "/synthetic/5.sock", "msgId": ID, "hostSessionId": format!("local_{ID2}"), "expiresAtMs": 5 },
            "sender": sender, "message": message });
        assert_eq!(call.body, js::stringify(&wanted));
        send(Some(json!({ "requestId": "x" }))).await.unwrap();
        assert_eq!(server.last().body, js::stringify(&with(&wanted, "phoneInput", json!({ "requestId": "x" }))));
        // A message with another ID: the relay refuses it as target-changed.
        server.set("/deliver-bound", 200, &json!({ "outcome": "not-sent", "reason": "target-changed" }));
        assert_eq!(send(None).await, Ok(checks::Outcome::NotSent("target-changed")));
        relay.stop().await;
        assert_eq!(send(None).await.unwrap_err().status, None);
    });
}
