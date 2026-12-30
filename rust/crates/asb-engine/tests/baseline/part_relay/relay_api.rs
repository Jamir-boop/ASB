//! `test/machine-relay-api.test.mjs` without the start of the relay (`supervisor.rs`), and the wake of `test/desktop-wake.test.mjs` with a made-up binder.
//! The tests with the loopback routes are in the part of the server.

use std::sync::atomic::AtomicUsize;
use std::time::Instant;

use asb_core::process::process_start;
use asb_core::sources::AppSource;
use asb_engine::relay::checks::*;
use asb_engine::relay::homes::{RelayHome, relay_homes};
use asb_engine::relay::outbox::{OutboxError, write_outbox};
use asb_engine::targets::not_sent_message;
use tokio::net::UnixListener;

use super::*;

const ABSENT: &str = "ffffffffffffffff";

fn message() -> Value {
    json!({ "targetSessionId": ID, "sender": { "machineId": A, "sessionId": ID2, "name": "claude-task", "mode": "prompting", "agent": "claude" },
        "message": exact_message(ID) })
}

fn control() -> Value {
    json!({ "targetSessionId": ID, "sender": { "machineId": A, "sessionId": ID2, "name": "codex-task", "mode": "unknown", "agent": "codex" },
        "control": { "action": "peer_message_status", "orig_msg_id": ID, "status": "delivered" } })
}

/// `value` with this value at a JSON pointer; `null` as the change removes the key.
fn edited(value: &Value, pointer: &str, change: Value) -> Value {
    let mut value = value.clone();
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    let parent = value.pointer_mut(parent).unwrap().as_object_mut().unwrap();
    if change.is_null() {
        drop(parent.shift_remove(key))
    } else {
        drop(parent.insert(key.into(), change))
    }
    value
}

#[test]
fn the_relay_body_has_exactly_the_plan_9_7_keys_and_types() {
    let is_valid = |value: &Value| valid_relay_body(&value.clone().into(), false);
    let with_machine = |value: &Value| valid_relay_body(&value.clone().into(), true);
    assert!(is_valid(&message()) && is_valid(&control()));
    for name in ["Phone", "Phone-2", "user", "user-12"] {
        assert!(!is_valid(&edited(&message(), "/sender/name", json!(name))), "{name}");
    }
    let to_member = edited(&message(), "/machineId", json!(B));
    assert!(with_machine(&to_member) && !is_valid(&to_member) && !with_machine(&message()));
    let mut full = control();
    for (name, value) in [
        ("status_detail", json!("refused")),
        ("reason", json!("r".repeat(1000))),
        ("drop_reason", json!("queue-full")),
        ("dropped_msg_ids", json!([ID; 32].repeat(8))),
    ] {
        full["control"][name] = value;
    }
    assert!(is_valid(&full));
    let hop = "1".repeat(24);
    for (pointer, change) in [
        ("/extra", json!(1)),
        ("/message", Value::Null),
        ("/control", control()["control"].clone()),
        ("/targetSessionId", json!("not-a-uuid")),
        ("/sender/machineId", json!("A".repeat(16))),
        ("/sender/machineId", json!("a".repeat(15))),
        ("/sender/sessionId", json!(1)),
        ("/sender/name", json!("")),
        ("/sender/name", json!("n".repeat(129))),
        ("/sender/name", json!("line\nbreak")),
        ("/sender/name", json!("c1\u{85}")),
        ("/sender/mode", json!("auto")),
        ("/sender/agent", json!("opencode")),
        ("/sender/extra", json!(true)),
        ("/sender/mode", Value::Null),
        ("/message/msgId", json!("x")),
        ("/message/text", json!("")),
        ("/message/text", json!("x".repeat(1_048_577))),
        ("/message/text", json!(5)),
        ("/message/hopChain", json!(vec![&hop; 33])),
        ("/message/hopChain", json!(["1".repeat(23)])),
        ("/message/hopChain", json!(["G".repeat(24)])),
        ("/message/hopChain", json!("x")),
        ("/message/extra", json!(1)),
    ] {
        assert!(!is_valid(&edited(&message(), pointer, change)), "{pointer}");
    }
    let longest = edited(&message(), "/message/text", json!("x".repeat(1_048_576)));
    assert!(is_valid(&edited(&longest, "/message/hopChain", json!(vec![&hop; 32]))));
    assert!(is_valid(&edited(&message(), "/sender/name", json!("n".repeat(128)))));
    for (name, change) in [
        ("action", json!("notify_when_idle")),
        ("orig_msg_id", json!("x")),
        ("status", json!("busy")),
        ("status_detail", json!("d".repeat(65))),
        ("reason", json!("r".repeat(1001))),
        ("drop_reason", json!("d".repeat(65))),
        ("dropped_msg_ids", json!(vec![ID; 257])),
        ("dropped_msg_ids", json!(["x"])),
        ("reason", json!(1)),
        ("msg_id", json!(ID)),
    ] {
        assert!(!is_valid(&edited(&control(), &format!("/control/{name}"), change)), "{name}");
    }
    for value in [json!(null), json!([]), json!("x"), json!({})] {
        assert!(!is_valid(&value));
    }
}

#[test]
fn relay_replies_and_member_peer_lists_are_checked_strictly() {
    let is_reply = |value: Value| valid_relay_reply(&value.into());
    assert!(is_reply(json!({ "ok": true, "outcome": "socket-written" })));
    for reason in ["machine-offline", "target-unavailable", "too-large", "rate-limited", "refused"] {
        assert!(is_reply(json!({ "ok": false, "reason": reason })));
    }
    for value in [
        json!({ "ok": true }),
        json!({ "ok": false, "reason": "other" }),
        json!({ "ok": true, "outcome": "socket-written", "extra": 1 }),
        json!({ "ok": "true", "outcome": "socket-written" }),
        json!(null),
    ] {
        assert!(!is_reply(value));
    }
    let good = json!({ "sessionId": ID, "name": "task", "agent": "codex", "status": "idle", "remoteControl": false });
    let list = |value: Value| peer_list(&value.into());
    let bad = [
        ("extra", json!(1)),
        ("name", json!("")),
        ("agent", json!("opencode")),
        ("status", json!("s".repeat(33))),
        ("remoteControl", json!("no")),
        ("sessionId", json!("x")),
    ];
    let peers = std::iter::once(good.clone()).chain(bad.map(|(name, value)| with(&good, name, value)));
    let peer = Peer {
        session_id: ID.into(),
        name: "task".into(),
        agent: "codex".into(),
        status: "idle".into(),
        remote_control: false,
    };
    assert_eq!(list(json!({ "peers": peers.collect::<Value>() })), Some(vec![peer]));
    assert_eq!(list(json!({ "peers": vec![good; 257] })), None);
    assert_eq!(list(json!({ "peers": [], "extra": 1 })), None);
    assert_eq!(list(json!([])), None);
}

fn claude(projects_dir: String, fields: Value) -> AppSource {
    let mut source = json!({ "provider": "claude-desktop-code", "enabled": true, "projectsDir": projects_dir });
    source.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    AppSource::from_fields(&source)
}

fn home(path: String, remote_claude: &str, has_remote_control: bool) -> RelayHome {
    RelayHome { path, remote_claude: remote_claude.into(), has_remote_control }
}

#[test]
fn the_homes_list_dedupes_real_folders_keeps_the_first_override_adds_the_default_homes_and_reads_remote_control() {
    let folder = short_folder();
    let part = |part: &str| at(&folder, part);
    for name in ["home/.claude/sessions", "work/sessions", "extra"] {
        fs::create_dir_all(part(name)).unwrap();
    }
    std::os::unix::fs::symlink(part("work"), part("work-link")).unwrap();
    let pid = std::process::id();
    let record = |fields: Value| {
        let mut record = json!({ "pid": pid, "procStart": process_start(pid) });
        record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        record.to_string()
    };
    let remote = json!({ "sessionId": ID, "name": "task", "bridgeSessionId": "session_remote" });
    fs::write(part(&format!("work/sessions/{pid}.json")), record(remote)).unwrap();
    // A proxy row does not count as Remote Control.
    let proxy =
        json!({ "sessionId": ID2, "name": "proxy", "entrypoint": "asb-relay", "bridgeSessionId": "session_proxy" });
    fs::write(part(&format!("home/.claude/sessions/{pid}.json")), record(proxy)).unwrap();
    let sources = [
        AppSource::from_fields(&json!({ "provider": "codex", "enabled": true, "dataDir": part("codex") })),
        claude(part("work-link/projects"), json!({ "remoteClaude": "native" })),
        claude(part("work/projects"), json!({ "remoteClaude": "bridge" })),
        claude(part("missing/projects"), json!({})),
        claude(part("extra/projects"), json!({ "enabled": false })),
    ];
    let homes =
        relay_homes(&sources, &env(&[("CLAUDE_CONFIG_DIR", &part("extra"))]), &part("home"), &Default::default());
    // `has_remote_control` is always false outside Linux, as in 1.26.0.
    let wanted = [
        home(part("work"), "native", cfg!(target_os = "linux")),
        home(part("home/.claude"), "auto", false),
        home(part("extra"), "auto", false),
    ];
    assert_eq!(homes.unwrap(), wanted);
    let none = relay_homes(&[], &env(&[("CLAUDE_CONFIG_DIR", "extra")]), &part(""), &Default::default());
    assert_eq!(none.unwrap(), []);
}

#[test]
fn the_homes_list_uses_a_sessions_folder_once_when_a_profile_links_it_to_the_default_home() {
    run(async {
        let world = World::new(&[B]);
        fs::create_dir_all(world.at("home/.claude/sessions")).unwrap();
        fs::create_dir(world.at("profile")).unwrap();
        std::os::unix::fs::symlink(world.at("home/.claude/sessions"), world.at("profile/sessions")).unwrap();
        let sources = [claude(world.at("profile/projects"), json!({ "remoteClaude": "bridge" }))];
        let relay = world.relay(|_| ChildPlan::port(1));
        let homes = relay.homes(sources.to_vec()).await.unwrap();
        let wanted = json!({ "machineId": A, "machineName": "alpha",
            "homes": [{ "path": world.at("profile"), "remoteClaude": "bridge", "hasRemoteControl": false }] });
        assert_eq!(text_of(&homes), js::stringify(&wanted));
    });
}

fn invalid() -> Value {
    json!([400, { "error": "Invalid relay request." }])
}

fn wrong_machine() -> Value {
    json!([403, { "error": "The sender machine does not match." }])
}

#[test]
fn the_member_routes_use_the_relay_check_the_sender_machine_and_answer_without_a_relay() {
    run(async {
        let world = World::new(&[]);
        let relay = world.relay(|_| ChildPlan::port(1));
        let caller = pin(B);
        let deliver = async |relay: &RelaySupervisor, value: &Value| {
            both(relay.peer_deliver(value.clone().into(), &caller).await)
        };
        assert_eq!(both(relay.peer_peers().await), json!([200, { "peers": [] }]));
        assert_eq!(deliver(&relay, &edited(&message(), "/extra", json!(1))).await, invalid());
        assert_eq!(deliver(&relay, &message()).await, wrong_machine());
        let from_b = edited(&message(), "/sender/machineId", json!(B));
        let unavailable = json!([200, { "ok": false, "reason": "target-unavailable" }]);
        assert_eq!(deliver(&relay, &from_b).await, unavailable);
        assert_eq!(relay.relay_request("/peers", None, None).await.unwrap_err().code, "relay-unavailable");

        let peer =
            json!({ "sessionId": ID, "name": "task", "agent": "claude", "status": "idle", "remoteControl": true });
        let limited = json!({ "ok": false, "reason": "rate-limited" });
        let server = FakeRelay::new(&[
            ("GET /peers", 200, json!({ "peers": [peer, with(&peer, "name", "")] })),
            ("POST /deliver", 200, limited.clone()),
        ])
        .await;
        let world = World::new(&[B]);
        let relay = world.started(&server).await;
        assert_eq!(both(relay.peer_peers().await), json!([200, { "peers": [peer] }]));
        assert_eq!(deliver(&relay, &from_b).await, json!([200, limited]));
        let calls = server.calls.borrow().clone();
        for (call, (method, path)) in calls.iter().zip([("GET", "/peers"), ("POST", "/deliver")]) {
            assert_eq!((&*call.method, &*call.path), (method, path));
            assert_eq!(call.authorization, format!("Bearer {}", token()));
            assert_eq!(call.host, format!("127.0.0.1:{}", server.port));
        }
        assert_eq!((calls.len(), &*calls[0].body, &calls[1].body), (2, "", &js::stringify(&from_b)));
        // A reply of another shape is not passed on.
        server.set("POST /deliver", 200, &json!({ "ok": true }));
        assert_eq!(deliver(&relay, &from_b).await, unavailable);
    });
}

/// A server that keeps each connection open after this text.
async fn hanging_server(text: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    spawn_local(async move {
        let mut streams = Vec::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            stream.write_all(text.as_bytes()).await.unwrap();
            streams.push(stream);
        }
    });
    port
}

#[test]
fn the_call_to_the_relay_has_one_total_deadline_also_after_the_reply_headers() {
    run(async {
        // Headers, part of the body, and then nothing.
        let port = hanging_server("HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"ok\":").await;
        let world = World::new(&[B]);
        let relay = world.relay(move |_| ChildPlan::port(port));
        relay.start().await;
        let started = Instant::now();
        let error = relay.relay_request("/deliver", Some(&message().into()), Some(150)).await.unwrap_err();
        assert_eq!((&*error.code, &*error.message), ("relay-unavailable", "The message relay did not answer."));
        assert!(started.elapsed() < Duration::from_secs(1));
    });
}

fn peers(relay: &RelaySupervisor) -> Value {
    relay.remote_peers().to_value()["peers"].clone()
}

#[test]
fn send_and_remote_peers_use_the_member_lists_offline_at_once_and_errors_map_to_the_plan_2_3_reasons() {
    run(async {
        let server = FakeRelay::new(&[]).await;
        let world = World::new(&[B, C]);
        let listed = json!({ "sessionId": ID, "name": "codex-task", "agent": "codex", "status": "busy", "remoteControl": false });
        let written = json!({ "ok": true, "outcome": "socket-written" });
        type Answer = Rc<RefCell<Result<ClientReply, ClientError>>>;
        let answer: Answer = Rc::new(RefCell::new(reply(200, written.clone())));
        let (next, list) = (answer.clone(), json!({ "peers": [listed, { "bad": true }] }));
        world.client.answers(move |call| match &*call.path {
            "/peer/v1/peers" if machine_of(call) == B => reply(200, list.clone()),
            "/peer/v1/peers" => Err(lost(false)),
            _ => next.borrow().clone(),
        });
        let relay = world.started(&server).await;
        until("the list of B", || peers(&relay).as_array().unwrap().len() == 1).await;
        let mut row = json!({ "machineId": B, "machineName": "beta", "online": true });
        row.as_object_mut().unwrap().extend(listed.as_object().unwrap().clone());
        assert_eq!(text_of(&relay.remote_peers()), js::stringify(&json!({ "peers": [row] })));
        let calls = world.client.calls.take();
        assert_eq!(calls.iter().map(|call| &*call.tls.fingerprint).collect::<Vec<_>>(), ["own", "own"]);

        let send = async |pointer: &str, change: Value| {
            let body = edited(&edited(&message(), "/machineId", json!(B)), pointer, change);
            both(relay.send(body.into()).await)
        };
        let usual = async || send("/targetSessionId", json!(ID)).await;
        let ok = json!([200, written]);
        let refused = |reason: &str| json!([200, { "ok": false, "reason": reason }]);
        assert_eq!(usual().await, ok);
        let [call] = &world.client.take()[..] else { panic!("one request") };
        assert_eq!((&*call.path, call.method, machine_of(call)), ("/peer/v1/deliver", "POST", B));
        assert_eq!((call.timeout, &*call.last_address), (Duration::from_secs(10), ""));
        assert_eq!(js::stringify(&body_of(call)), js::stringify(&message()));
        // The delivery goes first to the address that the read-only polls proved.
        world.group.change(0, |state| state.last_address = "10.0.0.3".into());
        assert_eq!(usual().await, ok);
        assert_eq!(world.client.take()[0].last_address, "10.0.0.3");
        assert_eq!(send("/extra", json!(1)).await, invalid());
        assert_eq!(send("/sender/machineId", json!(B)).await, invalid());
        for machine_id in [A, ABSENT] {
            assert_eq!(send("/machineId", json!(machine_id)).await, refused("refused"));
        }
        // The member without a peer list is offline: no request.
        assert_eq!(send("/machineId", json!(C)).await, refused("machine-offline"));
        assert_eq!(world.client.take_paths(), [""; 0]);
        // Plan 8.1, 8.4: "not sent" only with proof; `unknown` when the member can have the message.
        let error = |status| reply(status, json!({ "error": "x" }));
        let mut cases = vec![(Err(lost(false)), "machine-offline"), (Err(lost(true)), "unknown")];
        cases.extend([400, 401, 403, 410].map(|status| (error(status), "refused")));
        cases.extend([404, 413, 429, 500, 502].map(|status| (error(status), "unknown")));
        cases.extend([json!({ "ok": true }), Value::Null].map(|body| (reply(200, body), "unknown")));
        for (reason, wanted) in [
            ("unknown", "unknown"),
            ("too-large", "too-large"),
            ("rate-limited", "rate-limited"),
            ("target-unavailable", "unknown"),
            ("refused", "unknown"),
            ("machine-offline", "unknown"),
        ] {
            cases.push((reply(200, json!({ "ok": false, "reason": reason })), wanted));
        }
        for (reply, reason) in cases {
            let text = format!("{reply:?}");
            *answer.borrow_mut() = reply;
            assert_eq!(usual().await, refused(reason), "{text}");
        }
        *answer.borrow_mut() = reply(200, written);
        assert_eq!(usual().await, ok);
        // A list older than 15 s, or a poller that says offline, is offline.
        world.client.take();
        world.advance(16_000);
        assert_eq!((peers(&relay), usual().await), (json!([]), refused("machine-offline")));
        world.advance(-16_000);
        world.group.change(0, |state| state.is_online = false);
        assert_eq!((peers(&relay), usual().await), (json!([]), refused("machine-offline")));
        assert_eq!(world.client.take_paths(), [""; 0]);
    });
}

#[test]
fn every_exact_member_reason_has_a_not_sent_message() {
    for reason in EXACT_REASONS {
        let message = not_sent_message(reason).unwrap_or_else(|| panic!("{reason}"));
        assert!(message.len() > 1 && message.ends_with('.') && !message.contains(['—', '\n']), "{message}");
    }
}

const RESOLVE: &str = "/peer/v2/resolve-session";
const DELIVER: &str = "/peer/v2/deliver";

type Answers = Rc<RefCell<Box<dyn Fn(&PeerCall) -> Result<ClientReply, ClientError>>>>;

fn answers(answer: impl Fn(&PeerCall) -> Result<ClientReply, ClientError> + 'static) -> Answers {
    Rc::new(RefCell::new(Box::new(answer)))
}

fn ready_reply() -> Result<ClientReply, ClientError> {
    reply(200, json!({ "api": 2, "outcome": "ready" }))
}

/// The reply of a member to an exact deliver, with the message ID of the request.
fn outcome_of(call: &PeerCall, outcome: &Value) -> Result<ClientReply, ClientError> {
    let mut body = json!({ "api": 2, "msgId": body_of(call)["message"]["msgId"] });
    body.as_object_mut().unwrap().extend(outcome.as_object().unwrap().clone());
    reply(200, body)
}

fn submits(call: &PeerCall) -> Result<ClientReply, ClientError> {
    outcome_of(call, &json!({ "outcome": "submitted" }))
}

/// A client whose member answers to a resolve and to a deliver, and has these sessions in its list.
fn member_answers(world: &World, resolve: &Answers, deliver: &Answers, list: &Rc<RefCell<Value>>) {
    let (resolve, deliver, list) = (resolve.clone(), deliver.clone(), list.clone());
    world.client.answers(move |call| match &*call.path {
        RESOLVE => resolve.borrow()(call),
        DELIVER => deliver.borrow()(call),
        "/peer/v1/peers" => reply(200, json!({ "peers": *list.borrow() })),
        _ => reply(200, json!({ "ok": true, "outcome": "socket-written" })),
    });
}

#[test]
fn send_exact_resolves_first_then_makes_at_most_one_deliver_to_the_reference_machine_only_with_honest_outcomes() {
    run(async {
        let world = World::new(&[B, C]);
        let (resolve, deliver) = (answers(|_| ready_reply()), answers(submits));
        member_answers(&world, &resolve, &deliver, &Rc::default());
        world.group.change(0, |state| state.last_address = "10.0.0.2".into());
        world.group.change(1, |state| state.is_online = false);
        let relay = world.relay(|_| ChildPlan::port(1));
        // Each send has a new message ID: one that already has an attempt is refused.
        let send = || exact_send(&new_id());
        let not_sent = Outcome::NotSent;

        let sent = send();
        let message = sent.message.to_value();
        assert_eq!(relay.send_exact(sent).await, Outcome::Submitted);
        let [resolved, delivered] = &world.client.take()[..] else { panic!("two requests") };
        assert_eq!((&*resolved.path, resolved.method, machine_of(resolved)), (RESOLVE, "POST", B));
        assert_eq!((resolved.timeout, &*resolved.last_address), (Duration::from_secs(4), "10.0.0.2"));
        assert_eq!(resolved.tls.fingerprint, "own");
        assert_eq!(js::stringify(&body_of(resolved)), js::stringify(&json!({ "api": 2, "target": target() })));
        // The deliver goes to the address that answered the resolve.
        assert_eq!((&*delivered.path, delivered.method, machine_of(delivered)), (DELIVER, "POST", B));
        assert_eq!((delivered.timeout, &*delivered.last_address), (Duration::from_secs(10), "10.0.0.9"));
        let body = json!({ "api": 2, "target": target(), "sender": with(&exact_sender(), "machineId", A), "message": message, "remainingMs": 9000 });
        assert_eq!(js::stringify(&body_of(delivered)), js::stringify(&body));
        assert_eq!(relay.send_exact(ExactSend { remaining_ms: 5000, ..send() }).await, Outcome::Submitted);
        let calls = world.client.take();
        assert_eq!((calls[1].timeout, &body_of(&calls[1])["remainingMs"]), (Duration::from_secs(5), &json!(4000)));

        // No request for a machine that is not another member, or for an offline member.
        for (machine_id, reason) in [(ABSENT, "unknown-machine"), (A, "unknown-machine"), (C, "machine-offline")] {
            let send = ExactSend { identity: identity_of(machine_id, &target()), ..send() };
            assert_eq!(relay.send_exact(send).await, not_sent(reason));
        }
        assert_eq!(world.client.take_paths(), [""; 0]);
        // A short budget or a body that fails the v2 check: the resolve only.
        for (send, reason) in [
            (ExactSend { remaining_ms: 1000, ..send() }, "binding-expired"),
            (ExactSend { remaining_ms: 0, ..send() }, "binding-expired"),
            (ExactSend { sender: with(&exact_sender(), "name", "").into(), ..send() }, "invalid-request"),
            (ExactSend { message: with(&exact_message(&new_id()), "text", "").into(), ..send() }, "invalid-request"),
        ] {
            assert_eq!(relay.send_exact(send).await, not_sent(reason));
            assert_eq!(world.client.take_paths(), [RESOLVE]);
        }

        let error = |status| reply(status, json!({ "error": "x" }));
        let unavailable = |reason: &str| reply(200, json!({ "api": 2, "outcome": "unavailable", "reason": reason }));
        // The resolve: no text went out, so every result is not-sent.
        let mut cases = vec![
            (Err(lost(false)), "machine-offline"),
            (error(404), "peer-upgrade-required"),
            (unavailable("not-live"), "not-live"),
            (unavailable("relay-unavailable"), "relay-unavailable"),
            (Err(lost(true)), "capability-unknown"),
            (error(500), "capability-unknown"),
            (reply(413, json!({})), "capability-unknown"),
            (reply(200, json!({ "api": 2, "outcome": "ready", "extra": 1 })), "capability-unknown"),
            (reply(200, json!({ "api": 1, "outcome": "ready" })), "capability-unknown"),
            (unavailable("weird"), "capability-unknown"),
            (reply(200, Value::Null), "capability-unknown"),
        ];
        cases.extend([400, 401, 403, 410, 429].map(|status| (error(status), "refused")));
        for (reply, reason) in cases {
            *resolve.borrow_mut() = Box::new(move |_| reply.clone());
            assert_eq!(relay.send_exact(send()).await, not_sent(reason));
            assert_eq!(world.client.take_paths(), [RESOLVE]);
        }
        *resolve.borrow_mut() = Box::new(|_| ready_reply());
        // The deliver.
        let fixed = |reply: Result<ClientReply, ClientError>, outcome| (answers(move |_| reply.clone()), outcome);
        let valid = |body: Value, outcome| (answers(move |call| outcome_of(call, &body)), outcome);
        let mut cases = vec![
            fixed(Err(lost(false)), not_sent("machine-offline")),
            fixed(Err(lost(true)), Outcome::Unknown),
            fixed(error(404), not_sent("peer-upgrade-required")),
            fixed(error(413), not_sent("too-large")),
            valid(json!({ "outcome": "submitted" }), Outcome::Submitted),
            valid(json!({ "outcome": "unknown" }), Outcome::Unknown),
            valid(json!({ "outcome": "not-sent", "reason": "target-changed" }), not_sent("target-changed")),
            valid(json!({ "outcome": "not-sent", "reason": "rate-limited" }), not_sent("rate-limited")),
            valid(json!({ "outcome": "not-sent", "reason": "weird" }), Outcome::Unknown),
            valid(json!({ "outcome": "submitted", "reason": "x" }), Outcome::Unknown),
            fixed(reply(200, json!({ "api": 2, "msgId": ID2, "outcome": "submitted" })), Outcome::Unknown),
            fixed(reply(200, json!({ "api": 2, "outcome": "submitted" })), Outcome::Unknown),
            fixed(error(500), Outcome::Unknown),
            fixed(reply(502, Value::Null), Outcome::Unknown),
        ];
        cases.extend([400, 401, 403, 410, 429].map(|status| fixed(error(status), not_sent("refused"))));
        for (index, (answer, outcome)) in cases.into_iter().enumerate() {
            deliver.swap(&answer);
            assert_eq!(relay.send_exact(send()).await, outcome, "{index}");
            let calls = world.client.take();
            let calls: Vec<(&str, &str)> = calls.iter().map(|call| (&*call.path, machine_of(call))).collect();
            assert_eq!(calls, [(RESOLVE, B), (DELIVER, B)]);
        }
    });
}

fn deliver_body() -> Value {
    json!({ "api": 2, "target": target(), "sender": with(&exact_sender(), "machineId", B), "message": exact_message(ID), "remainingMs": 9000 })
}

/// The reply to an exact deliver or receipt; an empty reason is none.
fn exact_reply(message_id: &str, outcome: &str, reason: &str) -> Value {
    let mut body = json!({ "api": 2, "msgId": message_id, "outcome": outcome });
    if !reason.is_empty() {
        body["reason"] = reason.into();
    }
    json!([200, body])
}

#[test]
fn the_member_routes_of_an_exact_send_bind_first_clamp_the_deadline_and_never_answer_404() {
    run(async {
        let unavailable = |reason: &str| json!([200, { "api": 2, "outcome": "unavailable", "reason": reason }]);
        let not_sent = |reason: &str| exact_reply(ID, "not-sent", reason);
        let request = json!({ "api": 2, "target": target() });
        let caller = pin(B);
        let resolve =
            async |relay: &RelaySupervisor, value: &Value| both(relay.peer_resolve_exact(value.clone().into()).await);
        let deliver = async |relay: &RelaySupervisor, value: &Value| {
            both(relay.peer_deliver_exact(value.clone().into(), &caller).await)
        };
        let binds = |world: &World| {
            let now = world.now();
            world.binder.answers(move |request| Ok(binding(&request.message_id, now + 10_000)));
        };

        // No relay.
        let world = World::new(&[]);
        binds(&world);
        let relay = world.relay(|_| ChildPlan::port(1));
        for value in [
            with(&request, "extra", 1),
            with(&request, "api", 1),
            edited(&request, "/target/appId", json!("x")),
            edited(&request, "/target/type", json!("claude-local")),
            edited(&request, "/target/sourceId", json!(7)),
            json!({ "api": 2 }),
            Value::Null,
        ] {
            assert_eq!(resolve(&relay, &value).await, invalid(), "{value}");
        }
        assert_eq!(*world.binder.calls.borrow(), []);
        assert_eq!(resolve(&relay, &request).await, unavailable("relay-unavailable"));
        let calls = world.binder.calls.take();
        let reference = identity_of(A, &target()).reference;
        assert!(asb_core::references::is_uuid(&calls[0].message_id));
        let wanted = BindRequest {
            reference: reference.clone(),
            message_id: calls[0].message_id.clone(),
            remaining_ms: 0,
            wake: Wake::IfPossible,
        };
        assert_eq!(calls, [wanted]);
        for (code, reason) in
            [("not-live", "not-live"), ("caller-unregistered", "target-unavailable"), ("", "target-unavailable")]
        {
            world.binder.answers(move |_| Err(code));
            assert_eq!(resolve(&relay, &request).await, unavailable(reason));
        }

        world.binder.calls.take();
        for (pointer, change) in [
            ("/extra", json!(1)),
            ("/remainingMs", json!(10_001)),
            ("/remainingMs", json!(1.5)),
            ("/api", json!(1)),
            ("/sender/name", json!("a\nb")),
            ("/message/hopChain", json!("x")),
            ("/target/appId", json!("x")),
        ] {
            assert_eq!(deliver(&relay, &edited(&deliver_body(), pointer, change)).await, invalid(), "{pointer}");
        }
        let from_a = edited(&deliver_body(), "/sender/machineId", json!(A));
        assert_eq!(deliver(&relay, &from_a).await, wrong_machine());
        assert_eq!(*world.binder.calls.borrow(), []);
        for (code, reason) in
            [("", "target-unavailable"), ("target-changed", "target-changed"), ("scope-required", "target-unavailable")]
        {
            world.binder.answers(move |_| Err(code));
            assert_eq!(deliver(&relay, &deliver_body()).await, not_sent(reason));
        }
        binds(&world);
        world.binder.calls.take();
        assert_eq!(deliver(&relay, &deliver_body()).await, not_sent("relay-unavailable"));
        // The member deadline is min(remainingMs - 500, 8 s); the binding must end 5.5 s before it.
        let wanted = BindRequest { reference, message_id: ID.into(), remaining_ms: 8000, wake: Wake::WithinMs(2500) };
        assert_eq!(world.binder.calls.take(), [wanted]);
        for remaining in [6000, 500, 0] {
            let body = with(&deliver_body(), "remainingMs", remaining);
            assert_eq!(deliver(&relay, &body).await, not_sent("binding-expired"));
        }

        // With a relay.
        let submitted = exact_reply(ID, "submitted", "");
        let server = FakeRelay::new(&[("POST /deliver-bound", 200, json!({ "outcome": "submitted" }))]).await;
        let world = World::new(&[B]);
        binds(&world);
        let relay = world.started(&server).await;
        assert_eq!(resolve(&relay, &request).await, json!([200, { "api": 2, "outcome": "ready" }]));
        assert_eq!(deliver(&relay, &deliver_body()).await, submitted);
        let call = server.last();
        assert_eq!((&*call.method, &*call.path), ("POST", "/deliver-bound"));
        let bound = json!({ "registryHome": "/synthetic/sessions", "runtimeSessionId": ID, "pid": 5, "procStart": "50",
            "messagingSocketPath": "/synthetic/5.sock", "msgId": ID, "expiresAtMs": world.now() + 2500 });
        let body = json!({ "binding": bound, "sender": deliver_body()["sender"], "message": exact_message(ID) });
        assert_eq!(call.body, js::stringify(&body));
        // A short remainingMs: the relay write must end before the member deadline.
        assert_eq!(deliver(&relay, &with(&deliver_body(), "remainingMs", 6100)).await, submitted);
        assert_eq!(js::parse(&server.last().body).unwrap()["binding"]["expiresAtMs"], json!(world.now() + 100));
        let count = server.count();
        assert_eq!(deliver(&relay, &with(&deliver_body(), "remainingMs", 6000)).await, not_sent("binding-expired"));
        assert_eq!(server.count(), count);

        let error = json!({ "error": "x" });
        let unknown = exact_reply(ID, "unknown", "");
        let changed = json!({ "outcome": "not-sent", "reason": "target-changed" });
        // An older relay.js has no /deliver-bound route (404); 400 and 401 are its checks before any write.
        for (status, body, wanted) in [
            (404, &error, not_sent("relay-unavailable")),
            (400, &error, not_sent("relay-unavailable")),
            (401, &error, not_sent("relay-unavailable")),
            (500, &error, unknown.clone()),
            (200, &changed, not_sent("target-changed")),
            (200, &json!({ "outcome": "unknown" }), unknown.clone()),
            (200, &json!({ "outcome": "not-sent", "reason": "weird" }), unknown.clone()),
            (200, &json!({ "outcome": "submitted", "extra": 1 }), unknown.clone()),
            (200, &json!({ "ok": true }), unknown.clone()),
            (200, &Value::Null, unknown.clone()),
        ] {
            server.set("POST /deliver-bound", status, body);
            assert_eq!(deliver(&relay, &deliver_body()).await, wanted, "{status} {body}");
        }

        // A relay that does not answer: unknown when the member deadline ends. The clock jumps forward after the binding check, so the relay call has
        // 100 ms left.
        let port = hanging_server("").await;
        let world = World::new(&[B]);
        binds(&world);
        let reads = Arc::new(AtomicUsize::new(usize::MAX / 2));
        let (count, clock) = (reads.clone(), world.clock.clone());
        let now =
            move || clock.load(Ordering::Relaxed) + if count.fetch_add(1, Ordering::Relaxed) == 2 { 7900 } else { 0 };
        let relay =
            RelaySupervisor::new(RelayOptions { now: Arc::new(now), ..world.options(move |_| ChildPlan::port(port)) });
        relay.start().await;
        settle().await;
        reads.store(0, Ordering::Relaxed);
        let started = Instant::now();
        assert_eq!(deliver(&relay, &deliver_body()).await, unknown);
        assert!(started.elapsed() < Duration::from_secs(2));
    });
}

/// A write of a receipt that the test wants.
type Outbox = Rc<RefCell<Result<(), OutboxError>>>;

/// A machine that sends to `B` and gets its receipts.
struct Sender {
    world: World,
    relay: RelaySupervisor,
    deliver: Answers,
    writes: Rc<RefCell<Vec<Write>>>,
    write: Outbox,
}

impl Sender {
    fn new() -> Self {
        let world = World::new(&[B, C]);
        let (deliver, writes) = (answers(submits), Rc::<RefCell<Vec<Write>>>::default());
        member_answers(&world, &answers(|_| ready_reply()), &deliver, &Rc::default());
        let write: Outbox = Rc::new(RefCell::new(Ok(())));
        let (kept, result) = (writes.clone(), write.clone());
        let options = RelayOptions {
            write_receipt: Some(Box::new(move |inbox, request, config_dir| {
                kept.borrow_mut().push((inbox, text_of(&request), config_dir));
                ready(result.borrow().clone())
            })),
            ..world.options(|_| ChildPlan::port(1))
        };
        Self { world, relay: RelaySupervisor::new(options), deliver, writes, write }
    }

    async fn send(&self, message_id: &str) -> Outcome {
        self.relay.send_exact(exact_send(message_id)).await
    }

    async fn receipt(&self, value: Value) -> Value {
        receipt_at(&self.relay, value).await
    }
}

async fn receipt_at(relay: &RelaySupervisor, value: Value) -> Value {
    both(relay.peer_deliver_exact(value.into(), &pin(B)).await)
}

fn no_receipt(message_id: &str) -> Value {
    exact_reply(message_id, "not-sent", "binding-expired")
}

#[test]
fn send_exact_saves_its_attempt_before_the_deliver_deletes_it_on_not_sent_and_refuses_a_repeated_message_id() {
    run(async {
        let sender = Sender::new();
        // The receipt can come before the reply of the deliver.
        let (relay, during) = (sender.relay.clone(), Rc::new(RefCell::new(Value::Null)));
        let (seen, deliver) = (during.clone(), sender.deliver.clone());
        sender.world.client.answer.replace(Rc::new(move |call| {
            if call.path == RESOLVE {
                return ready(ready_reply());
            }
            let (relay, seen, deliver) = (relay.clone(), seen.clone(), deliver.clone());
            Box::pin(async move {
                let id = body_of(&call)["message"]["msgId"].as_str().unwrap().to_owned();
                seen.replace(receipt_at(&relay, receipt_of(&id, json!({}))).await);
                deliver.borrow()(&call)
            })
        }));
        let first = new_id();
        assert_eq!(sender.send(&first).await, Outcome::Submitted);
        assert_eq!(*during.borrow(), exact_reply(&first, "submitted", ""));
        assert_eq!(sender.writes.borrow().len(), 1);
        sender.world.client.take();
        assert_eq!(sender.send(&first).await, Outcome::NotSent("invalid-request"));
        assert_eq!(sender.world.client.take_paths(), [""; 0]);
        // An unknown outcome keeps the attempt; a not-sent result deletes it, so its receipt and a new send of the message ID are as new.
        *sender.deliver.borrow_mut() = Box::new(|_| reply(500, json!({ "error": "x" })));
        let unknown = new_id();
        assert_eq!(sender.send(&unknown).await, Outcome::Unknown);
        assert_eq!(sender.send(&unknown).await, Outcome::NotSent("invalid-request"));
        *sender.deliver.borrow_mut() = Box::new(|_| reply(403, json!({ "error": "x" })));
        let refused = new_id();
        assert_eq!(sender.send(&refused).await, Outcome::NotSent("refused"));
        sender.writes.take();
        assert_eq!(sender.receipt(receipt_of(&refused, json!({}))).await, no_receipt(&refused));
        assert_eq!(*sender.writes.borrow(), []);
        sender.world.client.take();
        assert_eq!(sender.send(&refused).await, Outcome::NotSent("refused"));
        assert_eq!(sender.world.client.take_paths(), [RESOLVE, DELIVER]);
        // An attempt lives 30 minutes.
        *sender.deliver.borrow_mut() = Box::new(submits);
        sender.world.advance(30 * 60_000);
        assert_eq!(sender.send(&first).await, Outcome::Submitted);
        // At most 1024 attempts: the oldest goes out first.
        let ids: Vec<String> = (0..1024).map(|_| new_id()).collect();
        for id in &ids {
            sender.send(id).await;
        }
        sender.writes.take();
        assert_eq!(sender.receipt(receipt_of(&first, json!({}))).await, no_receipt(&first));
        let oldest = sender.receipt(receipt_of(&ids[0], json!({}))).await;
        assert_eq!((oldest, sender.writes.borrow().len()), (exact_reply(&ids[0], "submitted", ""), 1));
    });
}

/// Baseline bug kept (`src/machine-relay.mjs:630`, `:651`).
#[test]
fn two_equal_sends_at_the_same_time_both_go_out_and_a_not_sent_result_frees_the_message_id_of_both() {
    run(async {
        let sender = Sender::new();
        let count = Rc::new(Cell::new(0));
        sender.world.client.answer.replace(Rc::new(move |call| {
            let count = count.clone();
            Box::pin(async move {
                settle().await;
                if call.path == RESOLVE {
                    return ready_reply();
                }
                count.set(count.get() + 1);
                let refused = json!({ "outcome": "not-sent", "reason": "not-live" });
                outcome_of(&call, &if count.get() == 2 { refused } else { json!({ "outcome": "submitted" }) })
            })
        }));
        let id = new_id();
        let (one, two) = tokio::join!(sender.send(&id), sender.send(&id));
        assert_eq!((one, two), (Outcome::Submitted, Outcome::NotSent("not-live")));
        assert_eq!(sender.world.client.take_paths(), [RESOLVE, RESOLVE, DELIVER, DELIVER]);
        assert_eq!(sender.receipt(receipt_of(&id, json!({}))).await, no_receipt(&id));
        assert_eq!(sender.send(&id).await, Outcome::Submitted);
    });
}

#[test]
fn a_receipt_checks_the_shape_then_the_attempt_the_caller_the_time_and_the_count_and_writes_once_to_the_outbox() {
    run(async {
        let sender = Sender::new();
        let [one, two, other_reference, other_return] = [(); 4].map(|()| new_id());
        sender.send(&one).await;
        sender.send(&two).await;
        let other = identity_of(B, &with(&target(), "appId", ID2));
        let send = exact_send(&other_reference);
        let identity = Identity { reference: other.reference, ..send.identity.clone() };
        sender.relay.send_exact(ExactSend { identity, ..send }).await;
        sender.relay.send_exact(ExactSend { return_to: return_to(4243), ..exact_send(&other_return) }).await;
        for (pointer, change) in [
            ("/api", json!(1)),
            ("/control/action", json!("notify_when_idle")),
            ("/control/status", json!("busy")),
            ("/control/orig_msg_id", json!("x")),
            ("/control/text", json!("hello")),
            ("/control/reason", json!("r".repeat(1001))),
            ("/control/dropped_msg_ids", json!(["x"])),
            ("/control", json!(false)),
            ("/target", target()),
            ("/message", exact_message(ID)),
            ("/remainingMs", json!(1000)),
            ("/session_id", json!(ID)),
        ] {
            let value = edited(&receipt_of(&one, json!({})), pointer, change);
            assert_eq!(sender.receipt(value).await, invalid(), "{pointer}");
        }
        // The same reply for an unknown ID, another caller, and another member: no write.
        let unknown = new_id();
        assert_eq!(sender.receipt(receipt_of(&unknown, json!({}))).await, no_receipt(&unknown));
        for caller in [pin(C), B.to_owned() + &"e".repeat(48)] {
            let reply = sender.relay.peer_deliver_exact(receipt_of(&one, json!({})).into(), &caller).await;
            assert_eq!(both(reply), no_receipt(&one));
        }
        assert_eq!(*sender.writes.borrow(), []);

        // One valid write: the status fields, the reference, and the receiver of the sending task; never text.
        let fields =
            json!({ "status": "expired", "status_detail": "refused", "reason": "Refused by the inbox policy." });
        let submitted = |id: &str| exact_reply(id, "submitted", "");
        assert_eq!(sender.receipt(receipt_of(&one, fields)).await, submitted(&one));
        let reference = identity_of(B, &target()).reference;
        let request = json!({ "exactReceipt": { "runtimeSessionId": ID2, "pid": 4242, "procStart": "4242000", "reference": reference, "msgIds": [one],
            "status": "expired", "status_detail": "refused", "reason": "Refused by the inbox policy." } });
        let inbox = Some("/synthetic/run/4242.sock".to_owned());
        assert_eq!(sender.writes.take(), [(inbox, js::stringify(&request), "/synthetic/codex".into())]);
        // dropped_msg_ids: only live attempts with the same reference and the same receiver; never for another status.
        let written = || js::parse(&sender.writes.take()[0].1).unwrap()["exactReceipt"].clone();
        let ids = json!([two, one, other_reference, other_return, new_id()]);
        let dropped = json!({ "status": "dropped", "drop_reason": "queue-full", "dropped_msg_ids": ids });
        sender.receipt(receipt_of(&two, dropped)).await;
        let receipt = written();
        assert_eq!((&receipt["msgIds"], &receipt["drop_reason"]), (&json!([two, one]), &json!("queue-full")));
        sender.receipt(receipt_of(&two, json!({ "dropped_msg_ids": [one] }))).await;
        assert_eq!(written()["msgIds"], json!([two]));
        // At most 4 controls for one attempt (a use as a dropped ID does not count): the fifth writes nothing.
        for wanted in [submitted(&two), submitted(&two), no_receipt(&two)] {
            assert_eq!(sender.receipt(receipt_of(&two, json!({}))).await, wanted);
        }
        assert_eq!(sender.writes.take().len(), 2);
        // The outbox write: a failure before the connect is not-sent; after the write, unknown.
        let fails = |is_unsent| sender.write.replace(Err(OutboxError { message: "x".into(), is_unsent }));
        fails(true).unwrap();
        let receipt = receipt_of(&other_reference, json!({}));
        let unavailable = exact_reply(&other_reference, "not-sent", "target-unavailable");
        assert_eq!(sender.receipt(receipt.clone()).await, unavailable);
        fails(false).unwrap_err();
        assert_eq!(sender.receipt(receipt).await, exact_reply(&other_reference, "unknown", ""));
        // After 30 minutes the attempt is gone.
        sender.writes.take();
        sender.world.advance(30 * 60_000);
        assert_eq!(sender.receipt(receipt_of(&other_return, json!({}))).await, no_receipt(&other_return));
        assert_eq!(*sender.writes.borrow(), []);
    });
}

/// A relay on Windows with no other way to write a receipt.
async fn windows_relay(plan: ChildPlan) -> (World, RelaySupervisor) {
    let world = World::new(&[B, C]);
    member_answers(&world, &answers(|_| ready_reply()), &answers(submits), &Rc::default());
    fs::write(world.at("bin/bun.exe"), "").unwrap();
    fs::write(world.at("findstr.exe"), "").unwrap();
    let options = RelayOptions {
        platform: Platform::Windows,
        env: env(&[("PATH", &world.at("bin")), ("LOCALAPPDATA", &world.root)]),
        cat_path: world.at("findstr.exe"),
        ..world.options(move |_| plan.clone())
    };
    let relay = RelaySupervisor::new(options);
    relay.start().await;
    (world, relay)
}

#[test]
fn a_windows_engine_gives_each_receipt_to_its_relay_with_post_outbox_and_a_linux_engine_does_not() {
    run(async {
        let server = FakeRelay::new(&[]).await;
        let (_world, relay) = windows_relay(ChildPlan::port(server.port)).await;
        assert!(relay.is_running());
        let receipt = async |relay: &RelaySupervisor| {
            let id = new_id();
            relay.send_exact(exact_send(&id)).await;
            let reply = receipt_at(relay, receipt_of(&id, json!({}))).await;
            assert_eq!((&reply[0], &reply[1]["msgId"]), (&json!(200), &json!(id)));
            (id, json!([reply[1]["outcome"], reply[1]["reason"]]))
        };
        server.set("POST /outbox", 200, &json!({ "applied": 1 }));
        let (id, outcome) = receipt(&relay).await;
        assert_eq!(outcome, json!(["submitted", null]));
        let call = server.last();
        assert_eq!((server.count(), &*call.method, &*call.path), (1, "POST", "/outbox"));
        assert_eq!(call.authorization, format!("Bearer {}", token()));
        let request = json!({ "configDir": "/synthetic/codex", "messagingSocketPath": "/synthetic/run/4242.sock", "request": { "exactReceipt": {
            "runtimeSessionId": ID2, "pid": 4242, "procStart": "4242000", "reference": identity_of(B, &target()).reference, "msgIds": [id], "status": "delivered" } } });
        assert_eq!(call.body, js::stringify(&request));
        let unavailable = json!(["not-sent", "target-unavailable"]);
        let unknown = json!(["unknown", null]);
        for (status, body, wanted) in [
            (200, json!({ "outcome": "not-sent" }), &unavailable),
            (400, json!({ "error": "Invalid relay request." }), &unavailable),
            (401, json!({ "error": "Unauthorized." }), &unavailable),
            (404, json!({ "error": "Not found." }), &unavailable),
            (200, json!({ "outcome": "unknown" }), &unknown),
            (500, json!({ "error": "Failed." }), &unknown),
            (200, json!({ "applied": -1 }), &unknown),
            (200, json!({ "applied": 1, "extra": true }), &unknown),
        ] {
            server.set("POST /outbox", status, &body);
            assert_eq!(receipt(&relay).await.1, *wanted, "{status} {body}");
        }
        // No relay process: nothing goes out.
        let (_world, none) = windows_relay(ChildPlan::line("not json")).await;
        assert!(!none.is_running());
        assert_eq!(receipt(&none).await.1, unavailable);
        // Linux: the outbox socket. The made-up outbox is missing, so the result is not-sent, and the relay gets no request.
        let world = World::new(&[B, C]);
        member_answers(&world, &answers(|_| ready_reply()), &answers(submits), &Rc::default());
        let linux = world.started(&server).await;
        assert_eq!(receipt(&linux).await.1, unavailable);
        assert_eq!(server.count(), 9);
    });
}

#[test]
fn send_receipt_makes_one_control_post_to_the_sending_member_only_and_none_for_an_offline_or_unknown_member() {
    run(async {
        let world = World::new(&[B, C]);
        let answer = Rc::new(RefCell::new(reply(200, json!({}))));
        let next = answer.clone();
        world.client.answers(move |_| next.borrow().clone());
        world.group.change(0, |state| state.last_address = "10.0.0.2".into());
        world.group.change(1, |state| state.is_online = false);
        let relay = world.relay(|_| ChildPlan::port(1));
        let drops: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
        let send = async |body: Value| {
            let drops = drops.clone();
            let on_drop =
                move |id: &str, reason: &Units| drops.borrow_mut().push((id.into(), reason.to_string_lossy()));
            both(relay.send_receipt(body.into(), on_drop).await)
        };
        let control = json!({ "action": "peer_message_status", "orig_msg_id": ID, "status": "dropped", "drop_reason": "queue-full", "dropped_msg_ids": [ID] });
        let to = |machine_id: &str| json!({ "machineId": machine_id, "control": control });
        assert_eq!(send(to(B)).await, json!([200, { "sent": true }]));
        let [call] = &world.client.take()[..] else { panic!("one request") };
        assert_eq!((&*call.path, call.method, machine_of(call)), (DELIVER, "POST", B));
        assert_eq!((call.timeout, &*call.last_address), (Duration::from_secs(4), "10.0.0.2"));
        assert_eq!(js::stringify(&body_of(call)), js::stringify(&json!({ "api": 2, "control": control })));
        for machine_id in [C, ABSENT, A] {
            assert_eq!(send(to(machine_id)).await, json!([200, { "sent": false }]));
        }
        // A drop of a phone message of this machine stays here.
        assert_eq!(drops.take(), [(ID.to_owned(), "queue-full".to_owned())]);
        for body in [
            json!({ "machineId": B }),
            with(&to(B), "extra", 1),
            to("BBBBBBBBBBBBBBBB"),
            edited(&to(B), "/control/text", json!("x")),
            edited(&to(B), "/control/status", json!("busy")),
            Value::Null,
        ] {
            assert_eq!(send(body).await, invalid());
        }
        assert_eq!(world.client.take_paths(), [""; 0]);
        for handed_off in [true, false] {
            *answer.borrow_mut() = Err(lost(handed_off));
            assert_eq!(send(to(B)).await, json!([200, { "sent": handed_off }]));
        }
        assert_eq!(world.client.take().len(), 2);
    });
}

#[test]
fn write_outbox_writes_one_line_to_the_private_outbox_next_to_the_inbox_and_reads_one_applied_line() {
    run(async {
        let folder = short_folder();
        let part = |name: &str| at(&folder, &format!("run/{name}"));
        let runtime = at(&folder, "run");
        fs::create_dir(&runtime).unwrap();
        set_mode(&runtime, 0o700).unwrap();
        let listener = UnixListener::bind(part("77.out")).unwrap();
        set_mode(part("77.out"), 0o600).unwrap();
        let lines: Rc<RefCell<Vec<String>>> = Rc::default();
        // `None` gives no answer and no end.
        let answer: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(Some("{\"applied\":2}\n".into())));
        let (kept, next) = (lines.clone(), answer.clone());
        spawn_local(async move {
            let mut open = Vec::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut bytes = Vec::new();
                while !bytes.contains(&b'\n') && stream.read_buf(&mut bytes).await.unwrap() > 0 {}
                kept.borrow_mut().push(String::from_utf8(bytes).unwrap());
                let answer = next.borrow().clone();
                match answer {
                    // The writer can go away before the end of a long answer.
                    Some(text) => drop(stream.write_all(text.as_bytes()).await),
                    None => open.push(stream),
                }
            }
        });
        let request: Lossless = json!({ "exactReceipt": { "msgIds": [ID] } }).into();
        let write = async |inbox: &str, ms| write_outbox(inbox, &request, Duration::from_millis(ms)).await;
        let inbox = part("77.sock");
        assert_eq!(write(&inbox, 2000).await, Ok(2));
        assert_eq!(*lines.borrow(), [text_of(&request) + "\n"]);

        // Refused before any connect: the path rules and the mode rules.
        fs::write(part("file.out"), "").unwrap();
        set_mode(part("file.out"), 0o600).unwrap();
        let unsent = async |inbox: &str| assert!(write(inbox, 2000).await.unwrap_err().is_unsent, "{inbox}");
        let outside = format!("{runtime}/../run/77.sock");
        let bad = [&part("77.out"), &part("77"), &outside, &part("none.sock"), &part("file.sock")];
        for inbox in bad.map(|inbox| &**inbox).into_iter().chain(["relative/77.sock", ""]) {
            unsent(inbox).await;
        }
        set_mode(part("77.out"), 0o660).unwrap();
        unsent(&inbox).await;
        set_mode(part("77.out"), 0o600).unwrap();
        set_mode(&runtime, 0o755).unwrap();
        unsent(&inbox).await;
        set_mode(&runtime, 0o700).unwrap();
        // A stale socket file with no listener: the connect fails, so nothing was written.
        drop(UnixListener::bind(part("78.out")).unwrap());
        set_mode(part("78.out"), 0o600).unwrap();
        unsent(&part("78.sock")).await;
        assert_eq!(lines.borrow().len(), 1);

        // After the write: a close, an invalid reply, or no reply in time is not `unsent`.
        let unknown = async |ms| assert!(!write(&inbox, ms).await.unwrap_err().is_unsent);
        let long = "x".repeat(70 * 1024);
        for reply in ["", "{\"applied\":-1}\n", "{\"applied\":1,\"extra\":1}\n", "{\"error\":\"x\"}\n", "nope\n", &long]
        {
            answer.replace(Some(reply.into()));
            unknown(2000).await;
        }
        answer.replace(None);
        let started = Instant::now();
        unknown(100).await;
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(lines.borrow().len(), 8);
    });
}

#[test]
fn the_list_poll_skips_an_offline_member_so_its_timeouts_cannot_delay_the_lists_of_online_members() {
    run(async {
        let server = FakeRelay::new(&[]).await;
        let world = World::new(&[B, C]);
        world.group.change(1, |state| state.is_online = false);
        world.client.answers(|_| reply(200, json!({ "peers": [] })));
        let _relay = world.started(&server).await;
        until("a request", || world.client.list_reads() > 0).await;
        settle().await;
        let calls = world.client.calls.take();
        let calls: Vec<(&str, &str)> = calls.iter().map(|call| (&*call.path, machine_of(call))).collect();
        assert_eq!(calls, [("/peer/v1/peers", B)]);
    });
}

// On-demand proxy rows (`asb agent open-session` of a member session): one row for each opened session, its messages on the exact path.
fn desktop_target(session_id: &str) -> Value {
    json!({ "sourceId": "claude-desktop-code", "scopeTag": SCOPE_TAG, "type": "claude-local", "appId": format!("local_{session_id}") })
}

struct OnDemand {
    world: World,
    relay: RelaySupervisor,
    server: FakeRelay,
    resolve: Answers,
    deliver: Answers,
    list: Rc<RefCell<Value>>,
}

impl OnDemand {
    async fn new() -> Self {
        let written = json!({ "ok": true, "outcome": "socket-written" });
        let server = FakeRelay::new(&[("POST /deliver", 200, written)]).await;
        let world = World::new(&[B]);
        let (resolve, deliver) = (answers(|_| ready_reply()), answers(submits));
        let list = Rc::new(RefCell::new(json!([])));
        member_answers(&world, &resolve, &deliver, &list);
        let relay = world.started(&server).await;
        until("the first list", || world.client.list_reads() > 0).await;
        world.client.take();
        Self { world, relay, server, resolve, deliver, list }
    }

    async fn open_as(&self, app_id: &str, session_ids: &[&str], name: &str) -> bool {
        let identity = identity_of(B, &desktop_target(app_id));
        let session_ids = session_ids.iter().map(|id| (*id).to_owned()).collect();
        self.relay.open_on_demand(OnDemandSession { identity, session_ids, name: units(name) }).await
    }

    async fn open(&self, app_id: &str) -> bool {
        self.open_as(app_id, &[app_id], "Made-up task").await
    }

    fn opened(&self) -> Vec<String> {
        let peers = peers(&self.relay);
        peers.as_array().unwrap().iter().map(|peer| peer["sessionId"].as_str().unwrap().to_owned()).collect()
    }

    async fn send(&self, session_id: &str) -> Value {
        let sender = json!({ "machineId": A, "sessionId": ID2, "name": "made-up-sender", "mode": "prompting", "agent": "claude" });
        let message = json!({ "msgId": new_id(), "text": "Made-up text", "hopChain": [] });
        let body = json!({ "machineId": B, "targetSessionId": session_id, "sender": sender, "message": message });
        let reply = both(self.relay.send(body.into()).await);
        assert_eq!(reply[0], 200);
        reply[1].clone()
    }

    fn delivers(&self, outcome: Value) {
        *self.deliver.borrow_mut() = Box::new(move |call| outcome_of(call, &outcome));
    }
}

fn is_written() -> Value {
    json!({ "ok": true, "outcome": "socket-written" })
}

fn refused(reason: &str) -> Value {
    json!({ "ok": false, "reason": reason })
}

#[test]
fn an_on_demand_row_needs_a_ready_resolve_of_an_online_member_and_a_uuid_key() {
    run(async {
        let machine = OnDemand::new().await;
        let app_id = &*new_id();
        for answer in [
            reply(404, json!({ "error": "Not found." })),
            reply(200, json!({ "api": 2, "outcome": "unavailable", "reason": "not-live" })),
            reply(200, json!({ "api": 2, "outcome": "ready", "extra": 1 })),
            reply(500, Value::Null),
            Err(lost(false)),
        ] {
            let text = format!("{answer:?}");
            *machine.resolve.borrow_mut() = Box::new(move |_| answer.clone());
            assert!(!machine.open(app_id).await, "{text}");
        }
        *machine.resolve.borrow_mut() = Box::new(|_| ready_reply());
        machine.world.client.take();
        let local = format!("local_{app_id}");
        assert!(!machine.open_as(app_id, &[&local, "bridge:session_x"], "x").await);
        machine.world.group.change(0, |state| state.is_online = false);
        assert!(!machine.open(app_id).await);
        assert_eq!((machine.world.client.take_paths(), machine.opened()), (vec![], vec![]));
        machine.world.group.change(0, |state| state.is_online = true);
        // Ready: the resolve body is the v2 target, the row takes the first UUID key, and its name has no controls.
        let keys = [&*local, "ffffffff-ffff-4fff-8fff-ffffffffffff", app_id];
        assert!(machine.open_as(app_id, &keys, "Made-up\ntask").await);
        let calls = machine.world.client.take();
        assert_eq!(body_of(&calls[0]), json!({ "api": 2, "target": desktop_target(app_id) }));
        let row = json!({ "machineId": B, "machineName": "beta", "online": true, "sessionId": app_id, "name": "Made-up task", "agent": "claude",
            "status": "idle", "remoteControl": false });
        assert_eq!(text_of(&machine.relay.remote_peers()), js::stringify(&json!({ "peers": [row] })));
    });
}

#[test]
fn a_message_to_an_on_demand_row_goes_on_the_exact_path_and_a_session_that_its_member_lists_keeps_the_v1_path() {
    run(async {
        let machine = OnDemand::new().await;
        let app_id = &*new_id();
        assert!(machine.open(app_id).await);
        machine.world.client.take();
        assert_eq!(machine.send(app_id).await, is_written());
        let calls = machine.world.client.take();
        assert_eq!(calls.iter().map(|call| &*call.path).collect::<Vec<_>>(), [RESOLVE, DELIVER]);
        let body = body_of(&calls[1]);
        let shown = json!([body["target"], body["message"]["text"], body["sender"]["machineId"], body["remainingMs"]]);
        assert_eq!(shown, json!([desktop_target(app_id), "Made-up text", A, 9000]));
        // The outcomes: a v1 reason, `unknown`, or `refused` for another proved not-sent reason.
        for (outcome, reason) in [
            (json!({ "outcome": "not-sent", "reason": "rate-limited" }), "rate-limited"),
            (json!({ "outcome": "not-sent", "reason": "too-large" }), "too-large"),
            (json!({ "outcome": "not-sent", "reason": "not-live" }), "refused"),
            (json!({ "outcome": "not-sent", "reason": "binding-expired" }), "refused"),
            (json!({ "outcome": "unknown" }), "unknown"),
        ] {
            machine.delivers(outcome);
            assert_eq!(machine.send(app_id).await, refused(reason));
        }
        // A receipt from the member goes to the native sender through the local relay, from the proxy row.
        machine.delivers(json!({ "outcome": "submitted" }));
        machine.world.client.take();
        machine.send(app_id).await;
        let id = body_of(&machine.world.client.take()[1])["message"]["msgId"].as_str().unwrap().to_owned();
        let receipt = receipt_at(&machine.relay, receipt_of(&id, json!({}))).await;
        assert_eq!(receipt, exact_reply(&id, "submitted", ""));
        let sender = json!({ "machineId": B, "sessionId": app_id, "name": "Made-up task", "mode": "unknown", "agent": "claude" });
        let body =
            json!({ "targetSessionId": ID2, "sender": sender, "control": receipt_of(&id, json!({}))["control"] });
        assert_eq!(machine.server.last().body, js::stringify(&body));
        // With many listed sessions, the on-demand row comes first, so the relay's 32-row limit for each home never cuts it.
        let listed = |id: &str, name: String, status: &str| json!({ "sessionId": id, "name": name, "agent": "claude", "status": status, "remoteControl": false });
        let many = (0..40).map(|index| listed(&new_id(), format!("listed-{index}"), "idle"));
        machine.list.replace(many.collect());
        // The next list poll (every 5 s).
        until("the long list", || machine.opened().len() == 41).await;
        assert_eq!(machine.opened()[0], app_id);
        // Live on its member: the on-demand row stays out and a message takes the v1 path.
        machine.list.replace(json!([listed(app_id, "live-task".into(), "busy")]));
        until("the live row", || peers(&machine.relay)[0]["name"] == "live-task").await;
        assert_eq!(machine.opened().len(), 1);
        machine.world.client.take();
        assert_eq!(machine.send(app_id).await, is_written());
        assert_eq!(machine.world.client.take_paths(), ["/peer/v1/deliver"]);
    });
}

#[test]
fn an_on_demand_row_ends_30_min_after_its_last_use_and_a_65th_row_of_one_member_ends_the_least_recently_used() {
    run(async {
        let machine = OnDemand::new().await;
        let first = &*new_id();
        assert!(machine.open(first).await);
        // A message is a use: the 30 min start again.
        machine.world.advance(29 * 60_000);
        machine.send(first).await;
        machine.world.advance(29 * 60_000);
        assert_eq!(machine.opened(), [first]);
        machine.world.advance(60_000);
        assert_eq!(machine.opened(), [""; 0]);
        // Gone: a message takes the v1 path (here the member list is old on the made-up clock), never the exact path.
        machine.world.client.take();
        assert_eq!(machine.send(first).await, refused("machine-offline"));
        assert_eq!(machine.world.client.take_paths(), [""; 0]);

        let ids: Vec<String> = (0..65).map(|_| new_id()).collect();
        for id in &ids[..64] {
            assert!(machine.open(id).await);
        }
        // Open again is a use too: the second row is now the least recently used.
        assert!(machine.open(&ids[0]).await);
        assert!(machine.open(&ids[64]).await);
        let wanted: Vec<&String> = ids[2..64].iter().chain([&ids[0], &ids[64]]).collect();
        assert_eq!(machine.opened().iter().collect::<Vec<_>>(), wanted);
    });
}

#[test]
fn a_send_to_an_on_demand_row_tries_once_more_after_1_s_on_binding_expired_only_and_only_inside_its_time_budget() {
    run(async {
        let machine = OnDemand::new().await;
        let app_id = &*new_id();
        assert!(machine.open(app_id).await);
        let expired = json!({ "outcome": "not-sent", "reason": "binding-expired" });
        let submitted = json!({ "outcome": "submitted" });
        // The outcomes one after the other; the last one stays. Each deliver takes this time.
        let delivers = |outcomes: Vec<Value>, takes_ms: i64| {
            let (index, clock) = (Cell::new(0), machine.world.clock.clone());
            machine.world.client.take();
            *machine.deliver.borrow_mut() = Box::new(move |call| {
                clock.fetch_add(takes_ms, Ordering::Relaxed);
                let at = index.replace(index.get() + 1).min(outcomes.len() - 1);
                outcome_of(call, &outcomes[at])
            });
        };
        // binding-expired, then submitted: one more resolve and deliver of the same message after about 1 s.
        delivers(vec![expired.clone(), submitted.clone()], 0);
        let started = Instant::now();
        assert_eq!(machine.send(app_id).await, is_written());
        assert!(started.elapsed() >= Duration::from_secs(1));
        let calls = machine.world.client.take();
        assert_eq!(calls.iter().map(|call| &*call.path).collect::<Vec<_>>(), [RESOLVE, DELIVER, RESOLVE, DELIVER]);
        let (first, second) = (body_of(&calls[1]), body_of(&calls[3]));
        assert_eq!((&second["message"], &second["remainingMs"]), (&first["message"], &json!(9000)));
        let not_live = json!({ "outcome": "not-sent", "reason": "not-live" });
        let unknown = json!({ "outcome": "unknown" });
        for (outcomes, takes_ms, reason, count) in [
            // A second binding-expired is the refusal, with no third try.
            (vec![expired.clone()], 0, "refused", 2),
            // Another not-sent reason, or unknown: no retry.
            (vec![not_live, submitted.clone()], 0, "refused", 1),
            (vec![unknown, submitted.clone()], 0, "unknown", 1),
            // A first try that used most of the 28 s: no time for the resolve and a deliver that leaves the member its write, so no retry.
            (vec![expired, submitted], 16_000, "refused", 1),
        ] {
            delivers(outcomes, takes_ms);
            assert_eq!(machine.send(app_id).await, refused(reason));
            assert_eq!(machine.world.client.take_paths(), [RESOLVE, DELIVER].repeat(count));
        }
    });
}

// The relay halves of `test/desktop-wake.test.mjs`: the engine of the member wakes the session in the bind, and its relay writes once.
#[test]
fn open_session_and_a_send_to_a_member_whose_wake_is_too_slow_for_the_first_write_deliver_the_text_once() {
    run(async {
        let server = FakeRelay::new(&[("POST /deliver-bound", 200, json!({ "outcome": "submitted" }))]).await;
        // This machine (`b`) can wake the session, and the machine `a` sends.
        let member = World::new(&[A]);
        let binds = Rc::new(Cell::new(0));
        let (count, clock) = (binds.clone(), member.clock.clone());
        member.binder.answers(move |request| match request.wake {
            Wake::IfPossible => Ok(binding(&request.message_id, 0)),
            Wake::WithinMs(ms) => {
                assert_eq!((ms, request.remaining_ms), (2500, 8000));
                count.set(count.get() + 1);
                // The process listens after the wake time of the first deliver.
                let now = clock.fetch_add(if count.get() == 1 { 2500 } else { 500 }, Ordering::Relaxed);
                Ok(binding(&request.message_id, now + 10_000))
            }
        });
        member.group.own_id.set(B);
        let member_relay = member.started(&server).await;

        let sender = World::new(&[B]);
        let other = member_relay.clone();
        sender.client.answer.replace(Rc::new(move |call| {
            let (relay, body) = (other.clone(), body_of(&call).into());
            Box::pin(async move {
                let reply = match &*call.path {
                    RESOLVE => relay.peer_resolve_exact(body).await,
                    DELIVER => relay.peer_deliver_exact(body, &pin(A)).await,
                    _ => return Err(lost(false)),
                };
                Ok(ClientReply { status: reply.status, etag: String::new(), body: reply.body, address: String::new() })
            })
        }));
        let relay = sender.started(&FakeRelay::new(&[]).await).await;
        let session_id = new_id();
        let session = OnDemandSession {
            identity: identity_of(B, &desktop_target(&session_id)),
            session_ids: vec![session_id.clone()],
            name: units("Made-up wake task"),
        };
        assert!(relay.open_on_demand(session).await);
        assert_eq!((sender.client.take_paths(), binds.get()), (vec![RESOLVE.to_owned()], 0), "nothing starts there");
        let from = json!({ "machineId": A, "sessionId": ID2, "name": "made-up-claude", "mode": "prompting", "agent": "claude" });
        let message = json!({ "msgId": ID, "text": "Made-up slow wake text", "hopChain": [] });
        let body = json!({ "machineId": B, "targetSessionId": session_id, "sender": from, "message": message });
        assert_eq!(both(relay.send(body.into()).await), json!([200, is_written()]));
        assert_eq!(sender.client.take_paths(), [RESOLVE, DELIVER, RESOLVE, DELIVER]);
        assert_eq!((binds.get(), server.count()), (2, 1));
        assert_eq!(js::parse(&server.last().body).unwrap()["message"], message);
    });
}

#[test]
fn resolve_and_deliver_require_a_v2_target_and_delivery_has_a_bounded_deadline() {
    let resolve = json!({"api":2,"target":target()});
    for (path, value, valid) in [
        ("/api", json!(2), true),
        ("/api", json!(1), false),
        ("/extra", json!(1), false),
        ("/target/appId", Value::Null, false),
        ("/target/sourceId", json!("a/b"), false),
    ] {
        assert_eq!(valid_resolve_request(&edited(&resolve, path, value.clone()).into(), A), valid, "{path}");
        assert_eq!(valid_deliver_request(&edited(&deliver_body(), path, value).into(), A), valid, "{path}");
    }
    for (ms, valid) in [(0., true), (10000., true), (-1., false), (10001., false), (0.5, false)] {
        assert_eq!(valid_deliver_request(&with(&deliver_body(), "remainingMs", ms).into(), A), valid);
    }
}

#[test]
fn receipts_carry_only_status_control_and_the_local_or_peer_envelope() {
    for (path, value, valid) in [
        ("/status", json!("held"), true),
        ("/status", json!("dropped"), true),
        ("/status", json!("sent"), false),
        ("/orig_msg_id", json!("bad"), false),
        ("/text", json!("hidden"), false),
        ("/reason", json!("x".repeat(1001)), false),
    ] {
        let control = edited(&control()["control"], path, value);
        let local = json!({"machineId":A,"control":control}).into();
        let peer = json!({"api":2,"control":control}).into();
        assert_eq!(valid_receipt_body(&local), valid);
        assert_eq!(valid_receipt_request(&peer), valid);
        assert!(!valid_receipt_body(&peer));
        assert!(!valid_receipt_request(&local));
    }
}

#[test]
fn exact_replies_distinguish_refusals_from_invalid_replies() {
    for (body, expected) in [
        (json!({"api":2,"outcome":"ready"}), Some(Ok(()))),
        (json!({"api":2,"outcome":"unavailable","reason":"not-live"}), Some(Err("not-live"))),
        (json!({"api":2,"outcome":"ready","reason":"not-live"}), None),
        (json!({"api":2,"outcome":"unavailable","reason":"bad"}), None),
        (json!({"api":1,"outcome":"ready"}), None),
    ] {
        assert_eq!(resolve_reply(&body.into()), expected);
    }
    for (id, outcome, reason, expected) in [
        (ID, "submitted", "", Some(Outcome::Submitted)),
        (ID, "unknown", "", Some(Outcome::Unknown)),
        (ID, "not-sent", "not-live", Some(Outcome::NotSent("not-live"))),
        (ID, "not-sent", "bad", None),
        (ID, "submitted", "not-live", None),
        ("bad", "submitted", "", None),
    ] {
        let body = exact_reply(id, outcome, reason)[1].clone();
        assert_eq!(deliver_reply(&body.into()), expected.map(|outcome| (outcome, ID.to_owned())));
    }
}

#[test]
fn a_member_refusal_is_unknown_unless_the_reply_proves_nothing_was_sent() {
    for (status, reason, expected) in [
        (200, "too-large", "too-large"),
        (200, "rate-limited", "rate-limited"),
        (200, "refused", "unknown"),
        (200, "machine-offline", "unknown"),
        (403, "bad", "refused"),
        (410, "bad", "refused"),
        (500, "too-large", "unknown"),
    ] {
        let response = reply(status, json!({"ok":false,"reason":reason})).unwrap();
        assert_eq!(member_outcome(response).to_value(), json!({"ok":false,"reason":expected}));
    }
}
