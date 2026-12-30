//! The whole engine (`Engine::new`): the gateway, the group, and TLS on `127.0.0.1`, in front of a made-up relay program. The readers, the wake, and the
//! rates of the PC are not there.

use asb_bridge::relay::receipts::ForwardError;
use asb_core::hook_install::codex;
use asb_core::machine_group::PairedPhone;
use asb_core::machine_update::write_update_state;
use asb_core::phone_files::MAX_FILE_BYTES;
use asb_core::requests::RequestKind;
use asb_engine::gateway::{AddressKind, GatewayOptions, PhoneAddress};
use asb_engine::http::{Bytes, Call, Limits, Security, Target, send, tls};
use asb_engine::sounds::Sound;
use asb_engine::usage::LEDGER_FIRST_MS;
use asb_engine::wiring::{Engine, EngineOptions};
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;

use super::world::{find, route};
use super::*;
use crate::http::free_port;
use crate::part_group::machine_peers::{self, claude, row_id};
use crate::part_group::{TestClient, TestTimers};
use crate::part_relay::FakeRelay;

mod two_machines;

const LOOPBACK: &str = "127.0.0.1";
const LOCAL: &str = "local_11111111-1111-4111-8111-111111111111";
const LOCAL_ROW: &str = "claude-desktop-code:local_11111111-1111-4111-8111-111111111111";
const CLI: &str = "22222222-2222-4222-8222-222222222222";
/// The delays of the polls of a member.
const POLLS: [u64; 4] = [2_000, 5_000, 10_000, 30_000];
/// The token of the phone of the group.
const PHONE: &str = "fffffffffffffffffffffffffffffffffffffffffff";

fn token_hash(token: &str) -> String {
    Sha256::digest(token).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// An engine that runs.
struct Whole {
    home: Rc<Home>,
    engine: Engine,
    client: Client,
    id: String,
    timers: Rc<TestTimers>,
    requests: RequestStore,
    relay: FakeRelay,
    relay_starts: Rc<Cell<usize>>,
    sounds: Rc<RefCell<Vec<Sound>>>,
    logs: Rc<RefCell<Vec<String>>>,
}

/// One more change to the options of the board.
fn change_board(options: &mut EngineOptions, change: impl FnOnce(&mut SwitchboardOptions) + 'static) {
    let first = std::mem::replace(&mut options.change_board, Box::new(|_| {}));
    options.change_board = Box::new(move |board| {
        first(board);
        change(board);
    });
}

/// The group sends its requests to the other machines with this client.
fn use_client(options: &mut EngineOptions, client: &Rc<TestClient>) {
    let (first, client) = (std::mem::replace(&mut options.change_group, Box::new(|_| {})), client.clone());
    options.change_group = Box::new(move |group| {
        first(group);
        group.client = client;
    });
}

/// The board has these threads in place of the rows of the readers.
fn show(options: &mut EngineOptions, threads: &Rc<RefCell<Vec<Value>>>) {
    let threads = threads.clone();
    change_board(options, |board| {
        let machine = board.machine.clone();
        let rows = move || machine_peers::board_of(machine(), &threads.borrow(), js::now_ms());
        board.load_rows = Some(Rc::new(move || ready(Ok(rows()))));
    });
}

impl Whole {
    async fn new(name: &'static str, home: Home, change: impl Fn(&mut EngineOptions)) -> Self {
        home.folder("<home>/proc", 0o755);
        home.folder("<home>/.claude/sessions", 0o700);
        // The relay starts only with a `cat` for its rows.
        home.put("<home>/bin/cat", "#!/bin/sh\n", NOW, 0o755);
        let home = Rc::new(home);
        let submitted = json!({ "outcome": "submitted" });
        let relay = FakeRelay::new(&[("*", 200, json!({ "peers": [] })), ("/deliver-bound", 200, submitted)]);
        let timers = Rc::<TestTimers>::default();
        let (relay_starts, sounds, logs) = (Rc::<Cell<usize>>::default(), Rc::default(), Rc::default());
        // Something else can take a free port.
        for _ in 0..5 {
            let port = free_port().await;
            let kept: Rc<RefCell<Option<RequestStore>>> = Rc::default();
            let version = AsbVersion { version: "1.26.0".to_owned(), ..AsbVersion::default() };
            let mut options = EngineOptions::new(&home.env(), home.path(), port, &home.at("asb"), version);
            options.platform = Platform::Linux;
            options.source_token = TOKEN.to_owned();
            let played: Rc<RefCell<Vec<Sound>>> = Rc::clone(&sounds);
            options.play_sound = Some(Rc::new(move |sound| played.borrow_mut().push(sound)));
            options.change_gateway = Box::new(|gateway: &mut GatewayOptions| {
                gateway.host_name = name.to_owned();
                gateway.openssl = "/usr/bin/openssl".to_owned();
                gateway.list_addresses = Box::new(|| {
                    Ok(vec![PhoneAddress { address: LOOPBACK.into(), interface: "lo".into(), kind: AddressKind::Lan }])
                });
            });
            let (group_timers, lines) = (timers.clone(), Rc::<RefCell<Vec<String>>>::clone(&logs));
            options.change_group = Box::new(move |group| {
                group.host_name = name.to_owned();
                group.address_ok = |_, _| true;
                group.timers = group_timers;
                group.log = Box::new(move |line| lines.borrow_mut().push(line.to_owned()));
            });
            let start = relay.starter(&relay_starts);
            options.change_relay = Box::new(move |relay| relay.start = start);
            let (own_home, own_logs, requests) = (home.clone(), logs.clone(), kept.clone());
            options.change_board = Box::new(move |board| {
                isolate(board, &own_home, &TestClock::new(), &own_logs);
                // No request leaves the PC.
                board.fetch_rates = Rc::new(|_, _| ready(None));
                requests.replace(Some(board.requests.clone()));
            });
            change(&mut options);
            let engine = Engine::new(options).unwrap();
            if engine.start().await.is_err() {
                engine.stop(async {}).await.unwrap();
                continue;
            }
            let (client, id) = (Client::at(port), engine.gateway().identity().await);
            let requests = kept.take().unwrap();
            return Self { home, engine, client, id, timers, requests, relay, relay_starts, sounds, logs };
        }
        panic!("no free port");
    }

    /// The phone access listens, with these switches.
    async fn listening(self, switches: Value) -> Self {
        for _ in 0..5 {
            let mut settings = json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": free_port().await });
            settings.as_object_mut().unwrap().extend(switches.as_object().unwrap().clone());
            if self.engine.gateway().update_settings(settings.into()).await.unwrap().running {
                return self;
            }
        }
        panic!("no free port");
    }

    /// Changes only these phone settings.
    async fn switch(&self, change: Value) {
        let port = self.engine.gateway().status().await.unwrap().port;
        let mut settings = json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": port });
        settings.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        self.engine.gateway().update_settings(settings.into()).await.unwrap();
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let answer = self.client.post(path, &body).await;
        (answer.status, answer.json())
    }

    async fn rows(&self) -> Vec<Value> {
        self.dashboard().await["threads"].as_array().unwrap().clone()
    }

    async fn dashboard(&self) -> Value {
        let answer = self.client.get("/api/dashboard?force=1").await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()
    }

    async fn row(&self, id: &str) -> Value {
        find(&self.rows().await, id)
    }

    /// The row of this session on another machine of the group.
    fn there(&self, row_id: &str) -> String {
        format!("m:{}:{row_id}", self.id)
    }

    /// A request to the gateway of this machine, with the certificate of another machine or with the token of the phone, if no other one is given.
    async fn ask(
        &self,
        from: Option<&Self>,
        method: &'static str,
        path: &str,
        mut headers: Vec<(&'static str, String)>,
        body: Option<Bytes>,
    ) -> (u16, Value) {
        let config = match from {
            Some(machine) => machine.engine.group().tls().await.unwrap().client.unwrap(),
            None => tls::pinned_client(None).unwrap(),
        };
        if from.is_none() && !headers.iter().any(|(name, _)| *name == "authorization") {
            headers.push(("authorization", format!("Bearer {PHONE}")));
        }
        let gateway = self.engine.gateway();
        let fingerprint = gateway.credentials().await.unwrap().fingerprint;
        let port = gateway.status().await.unwrap().port;
        let security = Security::Pinned { config, fingerprint };
        let target = Target { host: LOOPBACK.into(), port: port.into(), security };
        let limits = Limits { total: Some(Duration::from_secs(20)), ..Limits::default() };
        let mut reply = send(&target, Call { method, path: path.into(), headers, body, limits }).await.unwrap();
        let raw = reply.bytes(usize::MAX).await.unwrap();
        (reply.status, js::parse(&String::from_utf8(raw).unwrap()).unwrap_or_default())
    }

    async fn member_get(&self, from: &Self, path: &str) -> (u16, Value) {
        self.ask(Some(from), "GET", path, vec![], None).await
    }

    async fn member_post(&self, from: &Self, path: &str, body: Value) -> (u16, Value) {
        self.ask(Some(from), "POST", path, vec![], Some(Bytes::from(body.to_string()))).await
    }

    /// The phone of the group pairs with this machine.
    async fn pair_phone(&self) {
        let phone = PairedPhone { id: "a".repeat(12), name: "Phone".into(), token_hash: token_hash(PHONE) };
        self.engine.group().phone_paired(phone).await;
    }

    /// The other machine joins the group of this one, and each one has the list of the other.
    async fn joined_by(&self, other: &Self) {
        let (status, invite) = self.post("/api/group/invite", json!({})).await;
        assert_eq!(status, 200, "{invite}");
        let join = json!({ "link": invite["link"], "name": "member" });
        let (status, reply) = other.post("/api/group/join", join).await;
        assert_eq!(status, 200, "{reply}");
        polled([self, other], "both machines online", async || {
            [self, other].iter().all(|machine| {
                let pollers = machine.engine.group().pollers();
                let state = pollers.first().map(|poller| poller.state());
                pollers.len() == 1 && state.is_some_and(|state| state.is_online && state.sessions.is_some())
            })
        })
        .await;
    }

    /// The messages that the relay wrote to a session of this machine.
    fn writes(&self) -> Vec<Value> {
        let calls = self.relay.calls.borrow();
        let writes = calls.iter().filter(|call| call.path == "/deliver-bound");
        writes.map(|call| js::parse(&call.body).unwrap()).collect()
    }

    async fn until_relay(&self, is_running: bool) {
        until("the relay", || self.engine.relay().is_running() == is_running).await;
    }

    async fn stop(self) -> Rc<Home> {
        self.engine.stop(async {}).await.unwrap();
        self.home
    }
}

/// Runs the polls of these machines until the state is there.
async fn polled(machines: [&Whole; 2], what: &str, is_there: impl AsyncFn() -> bool) {
    for _ in 0..1_000 {
        if is_there().await {
            return;
        }
        for machine in machines {
            machine.timers.fire_all(&POLLS).await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what}");
}

/// A home with one session of the Claude app that has a transcript and takes messages.
fn with_session() -> Home {
    let (home, now) = (Home::new(), js::now_ms());
    let session = json!({ "sessionId": LOCAL, "cliSessionId": CLI, "originCwd": "/work/synthetic", "createdAt": now - 120_000,
        "lastActivityAt": now });
    let folder = "<home>/.config/Claude/claude-code-sessions/a/b";
    home.put(&format!("{folder}/{LOCAL}.json"), &session.to_string(), now, 0o600);
    let at = |ago: i64| js::to_iso_string((now - ago) as f64).unwrap();
    let lines = [
        json!({ "type": "user", "timestamp": at(60_000), "sessionId": CLI, "cwd": "/work/synthetic", "entrypoint": "cli",
            "message": { "role": "user", "content": "Synthetic task" } }),
        json!({ "type": "assistant", "timestamp": at(10_000),
            "message": { "id": "reply-1", "role": "assistant", "stop_reason": "end_turn", "model": "claude-made-up-5", "usage": { "input_tokens": 10, "output_tokens": 5 }, "content": [{ "type": "text", "text": "Synthetic final reply." }] } }),
    ];
    let transcript = lines.map(|line| format!("{line}\n")).concat();
    home.put(&format!("<home>/.claude/projects/project-synthetic/{CLI}.jsonl"), &transcript, now, 0o600);
    home.folder("<home>/.claude/sessions", 0o700);
    let live = json!({ "sessionId": CLI, "entrypoint": "claude-desktop", "hostSessionId": LOCAL, "name": "made-up", "peerProtocol": 1,
        "messagingSocketPath": "/synthetic.sock" });
    home.record(0, "<home>/.claude", &live, now);
    home
}

/// The command prints this text after `ASB engine: `.
#[test]
fn a_port_that_another_program_has_ends_the_start() {
    run(async {
        let other = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
        let (home, port) = (Home::new(), other.local_addr().unwrap().port());
        let options = EngineOptions::new(&home.env(), home.path(), port, &home.at("asb"), AsbVersion::default());
        let engine = Engine::new(options).unwrap();
        let error = engine.start().await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
        assert!(error.to_string().contains(&port.to_string()), "{error}");
        assert_eq!(engine.address(), None);
        engine.stop(async {}).await.unwrap();
    });
}

/// `asb/tests/agent/installers.rs` has the hook command with the same sources.
#[test]
fn the_phone_status_lists_the_enabled_codex_homes_and_not_the_disabled_ones() {
    run(async {
        let home = Home::new();
        let source = |id: &str, provider: &str, is_enabled: bool| {
            home.folder(&format!("<home>/{id}"), 0o755);
            json!({ "id": id, "label": id, "launcher": "", "provider": provider, "dataDir": home.at(id), "enabled": is_enabled })
        };
        let sources = [
            source("codex", "codex", true),
            source("codex-two", "codex", true),
            source("codex-off", "codex", false),
            source("claude-desktop-code", "claude-desktop-code", true),
        ];
        let settings = json!({ "version": 1, "sources": sources });
        home.put("<home>/.config/asb/sources.json", &settings.to_string(), NOW, 0o600);
        let launcher = "/opt/asb-test/bin/asb";
        let hook = json!({ "type": "command", "command": format!("{launcher} agent codex-wait"), "timeout": codex::HOOK.timeout });
        let hooks = json!({ "hooks": { "PermissionRequest": [{ "matcher": ".*", "hooks": [hook] }] } });
        home.put("<home>/codex/hooks.json", &hooks.to_string(), NOW, 0o600);
        let whole = Whole::new("desk", home, |options| {
            options.env.insert("ASB_INSTALLED_LAUNCHER".to_owned(), launcher.to_owned());
        })
        .await;
        let status = whole.client.get("/api/phone").await.json();
        let wanted = json!([{ "dir": whole.home.at("codex"), "state": "installed" }, { "dir": whole.home.at("codex-two"), "state": "not installed" }]);
        assert_eq!((&status["codexHook"], &status["claudeHook"]), (&wanted, &json!([])));
        assert_eq!(Client { token: "wrong", ..whole.client }.get("/api/phone").await.status, 403);
        assert_eq!(whole.client.get("/api/service").await.json().get("codexHook"), None);
        whole.stop().await;
    });
}

#[test]
fn with_no_member_the_relay_runs_while_an_app_that_can_take_a_message_is_on_even_with_switches_off() {
    run(async {
        let whole = Whole::new("desk", Home::new(), |_| {}).await;
        let whole = whole.listening(json!({ "sendText": true, "answer": false, "message": false })).await;
        let (relay, board) = (whole.engine.relay(), whole.engine.board());
        relay.check().await;
        assert!(board.has_phone_message_source().await, "the Claude app is on by default");
        assert_eq!((relay.is_running(), whole.relay_starts.get()), (true, 1), "runs for the local board");
        // Changing phone switches keeps the relay running while a local message source is enabled.
        for name in ["message", "answer"] {
            whole.switch(json!({ name: true })).await;
            whole.until_relay(true).await;
            whole.switch(json!({ name: false })).await;
            relay.check().await;
            assert!(relay.is_running(), "{name}");
        }

        whole.switch(json!({ "message": true })).await;
        whole.until_relay(true).await;
        let sources = whole.client.get("/api/sources").await.json();
        let mut desktop = find(sources["sources"].as_array().unwrap(), "claude-desktop-code");
        desktop["enabled"] = false.into();
        let desktop = ["id", "provider", "label", "dataDir", "launcher", "enabled"]
            .into_iter()
            .filter_map(|name| Some((name.to_owned(), desktop.get(name)?.clone())))
            .collect::<serde_json::Map<_, _>>();
        let (status, reply) = whole.post("/api/sources", json!({ "source": desktop })).await;
        assert_eq!(status, 200, "{reply}");
        let rule = async || {
            relay.check().await;
            assert_eq!(relay.is_running(), board.has_phone_message_source().await);
            relay.is_running()
        };
        assert!(!rule().await, "the Claude app is off, and no other app has ASB Bridge");
        let config = "[plugins.\"asb-bridge@asb\"]\nenabled = true\n\n[plugins.other]\nenabled = false\n";
        whole.home.put("<home>/.codex/config.toml", config, NOW, 0o600);
        assert!(rule().await, "Codex with ASB Bridge");
        whole.home.remove("<home>/.codex/config.toml");
        assert!(!rule().await);
        let plugin = "<home>/.config/opencode/plugins/asb-bridge";
        whole.home.put(&format!("{plugin}/index.js"), "", NOW, 0o600);
        assert!(!rule().await, "no record of the plugin");
        let record = json!({ "schema": 1, "claudeConfigDir": whole.home.at(".claude") });
        whole.home.put(&format!("{plugin}/asb-bridge.json"), &record.to_string(), NOW, 0o600);
        assert!(rule().await, "OpenCode with ASB Bridge");
        whole.stop().await;
    });
}

/// The relay stays running for the local desktop board even when phone access toggles off and on.
#[test]
fn in_a_group_with_no_other_machine_the_relay_stays_running_when_phone_access_toggles() {
    run(async {
        let whole = Whole::new("desk", Home::new(), |_| {}).await;
        let whole = whole.listening(json!({ "sendText": true, "answer": true, "message": false })).await;
        assert_eq!(whole.post("/api/group/invite", json!({})).await.0, 200);
        whole.until_relay(true).await;
        for _ in 0..3 {
            whole.switch(json!({ "enabled": false })).await;
            whole.engine.relay().check().await;
            assert!(whole.engine.relay().is_running());
            whole.switch(json!({ "enabled": true })).await;
            whole.until_relay(true).await;
        }
        whole.stop().await;
    });
}

#[test]
fn a_receipt_of_the_relay_marks_a_phone_message_that_agy_dropped_and_a_bad_send_is_refused() {
    run(async {
        let agy = format!("antigravity:{CLI}");
        let row = json!({ "id": agy, "externalId": CLI, "provider": "antigravity", "source": "antigravity", "sourceId": "antigravity",
            "surface": "cli", "title": "Made up", "updatedAtMs": js::now_ms() });
        let home = Home::new();
        home.folder("<home>/.claude/sessions", 0o700);
        let live = json!({ "sessionId": CLI, "entrypoint": "agy-asb-bridge", "name": "made-up", "peerProtocol": 1,
            "messagingSocketPath": "/synthetic.sock" });
        home.record(0, "<home>/.claude", &live, NOW);
        let threads = Rc::new(RefCell::new(vec![row]));
        let whole = Whole::new("desk", home, |options| show(options, &threads)).await;
        let whole = whole.listening(json!({ "sendText": true, "message": true })).await;
        assert_eq!(whole.post("/api/group/invite", json!({})).await.0, 200);
        whole.pair_phone().await;
        whole.until_relay(true).await;

        let path = route(&agy, "message").replace("/api/", "/phone/v1/");
        let body = json!({ "messageId": "a".repeat(32), "text": "Made-up text." }).to_string();
        let headers = vec![("content-type", "application/json".to_owned())];
        let reply = whole.ask(None, "POST", &path, headers, Some(Bytes::from(body))).await;
        assert_eq!(reply, (200, json!({ "sent": true })));
        let undelivered = async || {
            let list = whole.client.get("/api/dashboard?text=1").await.json();
            find(list["threads"].as_array().unwrap(), &agy)["undelivered"].clone()
        };
        assert_eq!(undelivered().await, Value::Null);

        let engine = whole.relay.engine.borrow().clone().unwrap();
        let control = json!({ "action": "peer_message_status", "orig_msg_id": whole.writes()[0]["message"]["msgId"], "status": "dropped",
            "drop_reason": "expired-in-mailbox" });
        let receipt = json!({ "machineId": whole.id, "control": control });
        assert!(engine("/api/relay/receipt", Some(receipt.into())).await.is_ok());
        let notes = undelivered().await;
        assert_eq!([&notes[0]["reason"], &notes[0]["preview"]], ["expired-in-mailbox", "Made-up text."]);

        let refused = engine("/api/relay/send", Some(json!({}).into())).await;
        assert_eq!(refused.unwrap_err(), ForwardError::HttpStatus(400));
        whole.stop().await;
    });
}

/// With phone access off, the start of the group opens the listener for the members directly after its first hello. So 1.26.0 names no network in it.
#[test]
fn the_first_hello_after_a_start_with_phone_access_off_has_no_network_and_the_next_one_has_it() {
    run(async {
        let whole = Whole::new("self-host", Home::new(), |_| {}).await.listening(json!({})).await;
        whole.switch(json!({ "enabled": false })).await;
        let port = whole.engine.gateway().status().await.unwrap().port;
        let home = Rc::into_inner(whole.stop().await).unwrap();
        let of = |letter: &str, name: &str| {
            json!({ "machineId": letter.repeat(16), "name": name, "certFingerprint": letter.repeat(64),
                "addresses": [{ "kind": "lan", "address": LOOPBACK }], "port": port, "addedBy": "a".repeat(16), "addedAtMs": 1 })
        };
        let group = json!({ "schema": 1, "groupId": "0123456789abcdef", "self": { "machineId": "a".repeat(16), "name": "self-host" },
            "members": [of("a", "self-host"), of("b", "peer")], "removed": [], "phones": [], "removedPhones": [] });
        home.put("<home>/.config/asb/group.json", &group.to_string(), NOW, 0o600);
        let members = Rc::<TestClient>::default();
        let whole = Whole::new("self-host", home, |options| use_client(options, &members)).await;
        let hellos = || -> Vec<String> {
            let calls = members.calls.borrow();
            calls.iter().map(|call| call.path.clone()).filter(|path| path.starts_with("/peer/v1/hello")).collect()
        };
        until("the first hello", || !hellos().is_empty()).await;
        assert_eq!(whole.engine.gateway().status().await.unwrap().listening.len(), 1, "for the members");
        // The next hello is 60 s after the end of the first one.
        until("the timer of the next hello", || whole.timers.delays().contains(&60_000)).await;
        whole.timers.fire_all(&[60_000]).await;
        until("the next hello", || hellos().len() == 2).await;
        assert_eq!(hellos(), ["/peer/v1/hello".to_owned(), format!("/peer/v1/hello?a=lan%3A{LOOPBACK}&p={port}")]);
        whole.stop().await;
    });
}

/// The phone has the same rule of its alerts as the PC.
#[test]
fn the_list_of_a_phone_asks_again_at_the_end_of_a_drawer_and_of_a_mute() {
    const HOUR: i64 = 3_600_000;
    run(async {
        for (flag, attention) in [("questionPending", "questionAttention"), ("actionRequired", "actionAttention")] {
            let clock = TestClock::new();
            let row = json!({ "id": "one", "state": "waiting", "questionPending": false, "actionRequired": false, "nativeUnread": null,
                "completionAtMs": 0 });
            let row = {
                let mut row = row;
                row[flag] = true.into();
                row
            };
            let rows = super::world::Rows::new(RefCell::new(vec![row]));
            let (time, own_rows) = (clock.clone(), rows.clone());
            let whole = Whole::new("desk", Home::new(), move |options| {
                let (time, rows) = (time.clone(), own_rows.clone());
                change_board(options, move |board| {
                    board.now = time.clock();
                    board.load_rows = Some(super::world::made_up(&rows, &time));
                });
            })
            .await
            .listening(json!({}))
            .await;
            assert_eq!(whole.post("/api/group/invite", json!({})).await.0, 200);
            whole.pair_phone().await;
            // The board is open, so the PC plays its sounds.
            let window = "11111111-1111-4111-8111-111111111111";
            let ui = json!({ "clientId": window, "dirty": false, "profilesRevision": null, "profilesVisible": false, "sourcesRevision": null });
            assert_eq!(whole.post("/api/agent/ui", ui).await.0, 200);
            let _events = whole.client.stream(&format!("/api/events?ui={window}")).await;
            let phone_row = async || {
                whole.dashboard().await;
                let (status, list) = whole.ask(None, "GET", "/phone/v1/dashboard", vec![], None).await;
                assert_eq!(status, 200, "{list}");
                let row = find(list["threads"].as_array().unwrap(), "one");
                ["pending", attention, "drawer", "drawerUntilMs", "muted", "mutedUntilMs"].map(|name| row[name].clone())
            };
            let asks = || [json!(true), json!(true), json!(false), json!(0), json!(false), json!(0)];
            assert_eq!(phone_row().await, asks(), "{flag}");
            assert!(whole.sounds.borrow().is_empty(), "the first list is the baseline");
            for (count, action) in [(1, "drawer-in"), (2, "mute")] {
                let (status, reply) = whole.post(&route("one", action), json!({ "durationMs": HOUR })).await;
                assert_eq!(status, 200, "{reply}");
                let until_ms = clock.now() + HOUR;
                let hidden = match action {
                    "mute" => [json!(false), json!(false), json!(false), json!(0), json!(true), json!(until_ms)],
                    _ => [json!(false), json!(false), json!(true), json!(until_ms), json!(false), json!(0)],
                };
                clock.add(HOUR - 1);
                assert_eq!(phone_row().await, hidden, "{flag} {action}");
                assert_eq!(whole.sounds.borrow().len(), count - 1, "{flag} {action}");
                clock.add(1);
                assert_eq!(phone_row().await, asks(), "{flag} {action}");
                assert_eq!(whole.sounds.borrow().len(), count, "{flag} {action}");
                assert!(whole.sounds.borrow().iter().all(|sound| matches!(sound, Sound::Input(_))));
            }
            whole.stop().await;
        }
    });
}

/// The other changes of the phone switches
#[test]
fn the_message_switch_changes_the_rows_and_the_text_switch_the_reader_at_once() {
    run(async {
        let claude = Rc::new(RefCell::new(None));
        let kept = claude.clone();
        let whole = Whole::new("desk", with_session(), |options| {
            let kept = kept.clone();
            change_board(options, move |board| drop(kept.replace(Some(board.claude.local.clone()))));
        })
        .await;
        let whole = whole.listening(json!({ "sendText": false, "answer": false, "message": false })).await;
        whole.pair_phone().await;
        let can_message = async || {
            // No forced scan: the change makes the rows again.
            let list = whole.client.get("/api/dashboard").await.json();
            find(list["threads"].as_array().unwrap(), LOCAL_ROW).get("canMessage").cloned()
        };
        assert_eq!(can_message().await, None);
        whole.switch(json!({ "message": true })).await;
        whole.until_relay(true).await;
        assert_eq!(can_message().await, Some(json!(true)));
        whole.switch(json!({ "message": false })).await;
        assert_eq!(can_message().await, None);
        let claude = claude.take().unwrap();
        for is_on in [true, false] {
            whole.switch(json!({ "sendText": is_on })).await;
            assert!(!claude.use_question_text(is_on), "the reader already has {is_on}");
        }
        whole.stop().await;
    });
}

#[test]
fn the_approve_switch_off_closes_the_open_approvals_only() {
    const SESSION: &str = "33333333-3333-4333-8333-333333333333";
    run(async {
        let home = Home::new();
        super::phones(&home, &js::now_ms().into(), true);
        let whole = Whole::new("desk", home, |_| {}).await.listening(json!({})).await;
        let approval = || {
            json!({ "provider": "claude", "sessionKey": SESSION, "approval": { "kind": "tool", "title": "Allow Bash?",
                "display": [{ "label": "Command", "text": "echo synthetic", "mono": true }], "note": true } })
        };
        // A left out switch keeps its saved value, and a switch that it needs turns it off.
        for change in [
            json!({ "approve": false }),
            json!({ "answer": false }),
            json!({ "sendText": false }),
            json!({ "enabled": false }),
        ] {
            whole.switch(json!({ "sendText": true, "answer": true, "approve": true })).await;
            let question = json!([{ "question": "Q?", "options": [{ "label": "A" }], "multiSelect": false }]);
            let asked = whole.requests.open("claude", "other-session", Some(&question.into()), None).unwrap();
            let (_, held) = whole.post("/api/agent/wait", approval()).await;
            assert_eq!(held["wait"], true, "{change}: {held}");
            whole.switch(change.clone()).await;
            let open = |session: &str, kind| {
                let request = whole.requests.for_session("claude", session, Some(kind));
                request.map(|request| request.request_id.clone())
            };
            assert_eq!(open(SESSION, RequestKind::Approval), None, "{change}");
            let id = held["requestId"].as_str().unwrap();
            let reply = whole.requests.wait(id, 0, std::future::pending()).unwrap().await;
            assert_eq!(reply.to_json().to_value(), json!({ "state": "closed" }), "{change}");
            // The approve switch alone keeps the questions open.
            let is_kept = change == json!({ "approve": false });
            assert_eq!(open("other-session", RequestKind::Question), is_kept.then_some(asked), "{change}");
            whole.requests.close_all(None);
            // New hook approvals still open for the local desktop board even when phone switches are off.
            let (status, reopened) = whole.post("/api/agent/wait", approval()).await;
            assert_eq!((status, &reopened["wait"]), (200, &json!(true)), "{change}");
            whole.requests.close_all(None);
        }
        whole.stop().await;
    });
}

/// The files below this folder that have one of these texts.
fn files_with(folder: &str, texts: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for name in asb_core::folder::read_dir_sorted(folder).unwrap() {
        let path = format!("{folder}/{name}");
        let kind = fs::symlink_metadata(&path).unwrap().file_type();
        if kind.is_dir() {
            found.extend(files_with(&path, texts));
        } else if kind.is_file() {
            let content = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
            found.extend(texts.iter().any(|text| content.contains(text)).then_some(path));
        }
    }
    found
}

/// `asb/tests/hooks` has the program of the hook.
/// Runs itself again as the program, whose output is the log of the engine.
#[test]
fn a_phone_answers_a_request_after_the_listener_got_another_port_and_no_text_of_it_stays_in_a_file_or_a_log() {
    const TEXTS: [&str; 5] = ["ZQX7QUESTION", "ZQX7CHOICE", "ZQX7TYPED", "ZQX7COMMAND", "ZQX7NOTE"];
    const IS_PROGRAM: &str = "ASB_REQUEST_TEXTS";
    if std::env::var(IS_PROGRAM).is_err() {
        let name = "part_wiring::engine::a_phone_answers_a_request_after_the_listener_got_another_port_and_no_text_of_it_stays_in_a_file_or_a_log";
        let mut program = Command::new(std::env::current_exe().unwrap());
        program.args(["--exact", name, "--nocapture"]).env(IS_PROGRAM, "1");
        let output = crate::support::output_of(&mut program).unwrap();
        let [stdout, stderr] = [output.stdout, output.stderr].map(|text| String::from_utf8(text).unwrap());
        assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}{stderr}");
        // A line that the engine wrote is there.
        assert!(stderr.contains("ASB could not read its saved palette."), "{stderr}");
        assert!(!TEXTS.iter().any(|text| stdout.contains(text) || stderr.contains(text)), "{stdout}{stderr}");
        return;
    }
    let [question, choice, typed, command, note] = TEXTS;
    run(async {
        let switches = json!({ "sendText": true, "answer": true, "approve": true });
        let home = with_session();
        super::phones(&home, &js::now_ms().into(), true);
        let paired = home.read(".config/asb/phone.json").replace(&"c".repeat(64), &token_hash(PHONE));
        home.put("<home>/.config/asb/phone.json", &paired, js::now_ms(), 0o600);
        home.put("<home>/.local/state/asb/palette.json", "{", js::now_ms(), 0o600);
        let whole = Whole::new("desk", home, |_| {}).await.listening(switches).await;
        let port = async || whole.engine.gateway().status().await.unwrap().port;
        let from_phone = async |body: Value| {
            let path = route(LOCAL_ROW, "answer").replace("/api/", "/phone/v1/");
            whole.ask(None, "POST", &path, vec![], Some(Bytes::from(body.to_string()))).await
        };
        let hold = async |name: &str, content: &Value| {
            let body = json!({ "provider": "claude", "sessionKey": CLI, name: content });
            let (status, reply) = whole.post("/api/agent/wait", body).await;
            assert_eq!((status, &reply["wait"]), (200, &json!(true)), "{reply}");
            let list = whole.client.get("/api/dashboard?force=1&text=1").await.json();
            assert_eq!(find(list["threads"].as_array().unwrap(), LOCAL_ROW)[name]["requestId"], reply["requestId"]);
            reply["requestId"].as_str().unwrap().to_owned()
        };
        let wait = async |id: &str| whole.client.send("POST", &format!("/api/agent/wait/{id}"), &[], None).await.json();
        let is_answered = (200, json!({ "answered": true }));

        let options = json!([{ "label": choice }, { "label": "Other gadget" }]);
        let asked = json!({ "questions": [{ "question": question, "options": options, "multiSelect": true }] });
        let id = hold("question", &asked).await;
        let old_port = port().await;
        for _ in 0..5 {
            whole.switch(json!({ "port": free_port().await })).await;
            if whole.engine.gateway().status().await.unwrap().running {
                break;
            }
        }
        assert_ne!(port().await, old_port);
        let answers = json!([{ "selected": [choice], "other": typed }]);
        assert_eq!(from_phone(json!({ "requestId": id, "answers": answers })).await, is_answered);
        let answered = wait(&id).await;
        assert_eq!(answered["answers"], json!({ question: format!("{choice}, {typed}") }), "{answered}");

        let approval = json!({ "kind": "tool", "title": format!("Allow {command}?"), "note": true,
            "display": [{ "label": "Command", "text": format!("echo {command}"), "mono": true }] });
        for (answer, wanted) in [
            (
                json!({ "decision": "deny", "note": note }),
                json!({ "state": "answered", "decision": "deny", "note": note }),
            ),
            (json!({ "decision": "allow" }), json!({ "state": "answered", "decision": "allow" })),
        ] {
            let id = hold("approval", &approval).await;
            let mut answer = answer;
            answer["requestId"] = (*id).into();
            assert_eq!(from_phone(answer).await, is_answered);
            assert_eq!(wait(&id).await, wanted);
        }
        whole.dashboard().await;
        let logs = whole.logs.borrow().concat();
        assert!(!TEXTS.iter().any(|text| logs.contains(text)), "{logs}");
        let home = whole.stop().await;
        assert_eq!(files_with(home.path(), &TEXTS), [""; 0]);
        // The search finds a text that is there.
        assert!(!files_with(home.path(), &["Synthetic final reply."]).is_empty());
    });
}

#[test]
fn two_engines_without_a_paired_phone_share_the_chat_and_the_listener_for_members_ends_when_the_machine_leaves() {
    run(async {
        let switches = json!({ "sendText": true, "answer": true, "message": true });
        let a = Whole::new("board1", with_session(), |_| {}).await.listening(switches.clone()).await;
        let b = Whole::new("board2", with_session(), |_| {}).await.listening(switches).await;
        a.joined_by(&b).await;
        for engine in [&a, &b] {
            engine.switch(json!({ "enabled": false, "sendText": false, "message": false })).await;
            assert_eq!(engine.client.get("/api/group").await.json()["networkEnabled"], true);
            let refused = engine.engine.gateway().create_pairing().await.map(drop).unwrap_err();
            assert!(refused.message.contains("Turn on phone access first"), "{}", refused.message);
            engine.until_relay(true).await;
            engine.dashboard().await;
        }
        let (status, exported) = b.member_get(&a, "/peer/v1/sessions").await;
        assert_eq!((status, &exported["boardChat"], exported.get("phoneMessages")), (200, &json!(true), None));
        let row = find(exported["rows"].as_array().unwrap(), LOCAL_ROW);
        assert_eq!((&row["chat"], &row["canMessage"]), (&json!(true), &json!(true)));
        let there = b.there(LOCAL_ROW);
        polled([&a, &b], "the row of the member", async || a.row(&there).await["canMessage"] == true).await;
        let chat = a.client.get(&route(&there, "chat")).await;
        assert_eq!(chat.status, 200, "{}", chat.body);
        assert!(chat.body.contains("Synthetic final reply."));
        let message = json!({ "messageId": "e".repeat(32), "text": "Board." });
        assert_eq!(a.post(&route(&there, "message"), message).await, (200, json!({ "sent": true })));
        assert_eq!((a.writes().len(), b.writes().len()), (0, 1));
        assert_eq!(b.writes()[0]["message"]["text"], "Board.");
        assert_eq!(b.post("/api/group/leave", json!({})).await.0, 200);
        assert!(b.engine.gateway().status().await.unwrap().listening.is_empty());
        a.stop().await;
        b.stop().await;
    });
}

#[test]
fn two_engines_keep_phone_files_on_the_pc_of_the_session_and_the_home_removes_them_only_after_the_confirmation() {
    run(async {
        let switches = json!({ "sendText": true, "answer": true, "message": true });
        let a = Whole::new("files-home", with_session(), |_| {}).await.listening(switches.clone()).await;
        let b = Whole::new("files-member", with_session(), |_| {}).await.listening(switches).await;
        a.joined_by(&b).await;
        a.pair_phone().await;
        let there = b.there(LOCAL_ROW);
        let can_attach = async || a.row(&there).await["canAttach"] == true;
        polled([&a, &b], "the phone of the group on the member", can_attach).await;

        let file = |name: &str| vec![("x-asb-file-name", name.to_owned())];
        let from_phone = |name: &str| [file(name), vec![("x-asb-phone-device-id", "a".repeat(12))]].concat();
        let data = Some(Bytes::from_static(b"data"));
        let refused = b.ask(None, "POST", "/peer/v1/files", from_phone("one.txt"), data).await;
        assert_eq!(refused.0, 401, "the token of a phone is no certificate of a member");
        let big = Bytes::from(vec![0; MAX_FILE_BYTES + 1]);
        let refused = b.ask(Some(&a), "POST", "/peer/v1/files", from_phone("one.txt"), Some(big)).await;
        assert_eq!(refused, (413, json!({ "error": "The file is too large." })));
        let kept = |engine: &Whole| -> Vec<String> {
            let folder = engine.home.at(".local/state/asb/phone-files");
            asb_core::folder::read_dir_sorted(folder).unwrap_or_default()
        };
        assert!(kept(&b).is_empty());

        let upload = async |name: &str, data: Vec<u8>| {
            let (status, reply) = a.ask(None, "POST", "/phone/v1/files", file(name), Some(data.into())).await;
            assert_eq!(status, 200, "{reply}");
            reply["fileId"].as_str().unwrap().to_owned()
        };
        let send_files = async |message: &str, files: &[&String]| {
            let path = route(&there, "message").replace("/api/", "/phone/v1/");
            let body = json!({ "messageId": message.repeat(32), "text": "", "files": files }).to_string();
            a.ask(None, "POST", &path, vec![], Some(body.into())).await
        };
        let data = vec![0x5a; MAX_FILE_BYTES];
        let ids = [upload("..%2Fproof.TXT", data.clone()).await, upload("notes.md", b"notes".to_vec()).await];
        assert_eq!(kept(&a).len(), 2);
        let sent = (200, json!({ "sent": true }));
        assert_eq!(send_files("5", &[&ids[0], &ids[1]]).await, sent);
        assert_eq!((a.writes().len(), b.writes().len()), (0, 1));
        assert!(kept(&a).is_empty());
        let text = b.writes()[0]["message"]["text"].as_str().unwrap().to_owned();
        assert!(!text.contains(a.home.path()));
        let folders = kept(&b);
        assert_eq!(folders.len(), 2);
        assert!(!folders.iter().any(|id| ids.contains(id)));
        for (name, data) in [("proof.txt", &data[..]), ("notes.md", b"notes")] {
            let is_there =
                |id: &&String| fs::exists(b.home.at(&format!(".local/state/asb/phone-files/{id}/{name}"))).unwrap();
            let folder = b.home.at(&format!(".local/state/asb/phone-files/{}", folders.iter().find(is_there).unwrap()));
            let file = format!("{folder}/{name}");
            assert!(text.contains(&format!("Attached file: {file} ({name}, ")), "{text}");
            let mode = |file: &str| fs::metadata(file).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&folder), mode(&file)), (0o700, 0o600));
            assert!(fs::read(&file).unwrap() == data, "{name}");
            assert!(fs::exists(format!("{folder}/.sent")).unwrap());
        }
        // The same message again sends nothing.
        assert_eq!(send_files("5", &[&ids[0], &ids[1]]).await, sent);
        assert_eq!((b.writes().len(), kept(&b).len()), (1, 2));

        let pending = upload("pending.txt", b"pending".to_vec()).await;
        b.engine.gateway().stop().await.unwrap();
        let is_offline = async || !a.engine.group().pollers()[0].state().is_online;
        polled([&a, &a], "the member offline", is_offline).await;
        let error = json!({ "error": "Not confirmed. Try again: the session gets it only once." });
        assert_eq!(send_files("6", &[&pending]).await, (503, error));
        assert_eq!(kept(&a), [pending]);
        assert_eq!(b.writes().len(), 1);
        a.stop().await;
        b.stop().await;
    });
}

/// A session that works, and one whose task ended.
fn working(n: u32) -> Value {
    let now = js::now_ms();
    claude(
        n,
        json!({ "sourceId": "claude-desktop-code", "updatedAtMs": now - 1_000, "lifecycleRunning": true, "agentStartedAtMs": now - 5_000,
        "agentActivityAtMs": now - 1_000, "latestLifecycleAtMs": now - 1_000 }),
    )
}

fn done(n: u32) -> Value {
    let (now, mut row) = (js::now_ms(), working(n));
    let end = json!({ "lifecycleRunning": false, "latestLifecycleKind": "task_complete", "latestLifecycleAtMs": now - 500,
        "latestTaskEndedAtMs": now - 500, "latestAgentFinalAtMs": now - 500, "updatedAtMs": now - 500 });
    row.as_object_mut().unwrap().extend(end.as_object().unwrap().clone());
    row
}

#[test]
fn the_board_sync_shows_pins_mutes_and_the_drawer_on_the_other_engine_and_on_its_phone_until_it_is_off() {
    run(async {
        let (of_a, of_b) = (Rc::new(RefCell::new(vec![done(1), done(2)])), Rc::new(RefCell::new(vec![working(5)])));
        let a = Whole::new("engine-a", Home::new(), |options| show(options, &of_a)).await.listening(json!({})).await;
        let b = Whole::new("engine-b", Home::new(), |options| show(options, &of_b)).await.listening(json!({})).await;
        let outsider = Whole::new("engine-c", Home::new(), |_| {}).await.listening(json!({})).await;
        let act = async |engine: &Whole, id: &str, action: &str, body: Value| {
            let (status, reply) = engine.post(&route(id, action), body).await;
            assert_eq!(status, 200, "{action}: {reply}");
        };
        let shows = async |engine: &Whole, id: &str, name: &str, wanted: Value| {
            let is_there = async || {
                let rows = engine.rows().await;
                rows.iter().find(|row| row["id"] == id).is_some_and(|row| row[name] == wanted)
            };
            polled([&a, &b], &format!("{name} {wanted} of {id}"), is_there).await;
        };
        // A pins its own card before it is in a group: this stays local until the first sync.
        a.dashboard().await;
        act(&a, &row_id(1), "pin", json!({})).await;
        a.joined_by(&b).await;
        assert_eq!(b.client.get("/api/group").await.json()["boardSync"], true);
        // The board is open on A, so A plays sounds; this dashboard is its sound baseline.
        let ui = json!({ "clientId": "11111111-1111-4111-8111-111111111111", "dirty": false, "profilesRevision": null,
            "profilesVisible": false, "sourcesRevision": null });
        assert_eq!(a.post("/api/agent/ui", ui).await.0, 200);
        a.dashboard().await;

        // The first sync, then a pin that A sends, and one that B sends back.
        shows(&b, &a.there(&row_id(1)), "pinned", json!(true)).await;
        act(&a, &row_id(2), "pin", json!({})).await;
        shows(&b, &a.there(&row_id(2)), "pinned", json!(true)).await;
        assert_eq!(b.dashboard().await["pinnedOrder"], json!([a.there(&row_id(1)), a.there(&row_id(2))]));
        act(&b, &row_id(5), "pin", json!({})).await;
        shows(&a, &b.there(&row_id(5)), "pinned", json!(true)).await;
        assert_eq!(a.dashboard().await["pinnedOrder"], json!([row_id(1), row_id(2), b.there(&row_id(5))]));

        // A mute of a card of A, made on B, is the same on A.
        let mute = json!({ "durationMs": asb_core::limits::MUTE_DURATIONS_MS[0] });
        act(&b, &a.there(&row_id(1)), "mute", mute).await;
        shows(&a, &row_id(1), "muted", json!(true)).await;
        let times = |row: Value| [row["mutedUntilMs"].clone(), row["mutedAtMs"].clone()];
        assert_eq!(times(a.row(&row_id(1)).await), times(b.row(&a.there(&row_id(1))).await));

        // The task of B ends: A plays Done once. The drawer goes to A too, and the result that comes back plays no sound.
        of_b.replace(vec![done(5)]);
        assert_eq!(b.row(&row_id(5)).await["completionAttention"], true);
        shows(&a, &b.there(&row_id(5)), "completionAttention", json!(true)).await;
        assert_eq!(*a.sounds.borrow(), [Sound::Done]);
        let drawer = json!({ "durationMs": asb_core::limits::DRAWER_DURATIONS_MS[0] });
        act(&b, &row_id(5), "drawer-in", drawer).await;
        shows(&a, &b.there(&row_id(5)), "drawer", json!(true)).await;
        act(&b, &row_id(5), "drawer-out", json!({})).await;
        shows(&a, &b.there(&row_id(5)), "drawer", json!(false)).await;
        assert_eq!(a.row(&b.there(&row_id(5))).await["completionAttention"], true);
        assert_eq!(*a.sounds.borrow(), [Sound::Done]);

        // Sync off on B: the push of A gets 409, and B keeps its board. On again, B reads at once.
        let (status, off) = b.post("/api/group/settings", json!({ "boardSync": false })).await;
        assert_eq!((status, &off["boardSync"]), (200, &json!(false)));
        let saved = js::parse(&b.home.read(".config/asb/group-settings.json")).unwrap();
        assert_eq!(saved["boardSync"], false);
        act(&a, &row_id(2), "unpin", json!({})).await;
        let refused = (409, json!({ "error": "board-sync-off" }));
        assert_eq!(b.member_get(&a, "/peer/v2/board?since=0").await, refused);
        assert_eq!(b.row(&a.there(&row_id(2))).await["pinned"], true);
        assert_eq!(b.post("/api/group/settings", json!({ "boardSync": true })).await.1["boardSync"], true);
        shows(&b, &a.there(&row_id(2)), "pinned", json!(false)).await;

        // The phone of the group reads the board of B through its gateway: the same pins and mute.
        b.pair_phone().await;
        let (status, phone) = b.ask(None, "GET", "/phone/v1/dashboard", vec![], None).await;
        let own = b.dashboard().await;
        assert_eq!((status, &phone["pinnedOrder"]), (200, &own["pinnedOrder"]));
        let marked = |list: &Value| -> Vec<Value> {
            let rows = list["threads"].as_array().unwrap().iter();
            let rows = rows.filter(|row| row["pinned"] == true || row["muted"] == true);
            rows.map(|row| json!([row["id"], row["pinned"], row["muted"]])).collect()
        };
        assert_eq!(marked(&phone), marked(&own));
        assert_eq!(marked(&own).len(), 2);

        // The gateway has no route for the group settings, and the board route needs a member and a valid request.
        assert_eq!(b.member_get(&a, "/api/group/settings").await.0, 404);
        assert_eq!(b.member_post(&a, "/api/group/settings", json!({ "boardSync": false })).await.0, 404);
        // The update of a machine has its two member routes only.
        for path in ["/phone/v1/package", "/phone/v1/update", "/api/group/update"] {
            assert_eq!(b.member_post(&a, path, json!({})).await.0, 404, "{path}");
        }
        assert_eq!(b.member_get(&outsider, "/peer/v2/board?since=0").await.0, 401);
        assert_eq!(b.member_get(&a, "/peer/v2/board?since=x").await.0, 400);
        let extra = json!({ "api": 1, "entries": {}, "extra": 1 });
        assert_eq!(b.member_post(&a, "/peer/v2/board", extra).await.0, 400);
        assert_eq!((a.logs.take(), b.logs.take()), (vec![], vec![]));
        for engine in [a, b, outsider] {
            engine.stop().await;
        }
    });
}

#[test]
fn an_open_that_reads_the_row_with_persistent_unread_off_makes_it_read_on_the_other_engine() {
    run(async {
        let (of_a, of_b) = (Rc::new(RefCell::new(vec![working(1), working(2)])), Rc::default());
        let home = Home::new();
        home.put("<home>/bin/xdg-open", "#!/bin/sh\nexit 0\n", NOW, 0o755);
        let a = Whole::new("engine-a", home, |options| show(options, &of_a)).await.listening(json!({})).await;
        let b = Whole::new("engine-b", Home::new(), |options| show(options, &of_b)).await.listening(json!({})).await;
        a.dashboard().await;
        let mut events = b.client.stream("/api/events").await;
        a.joined_by(&b).await;
        // The rows of A come to the boards of B with no read of the list.
        // The reason is the change that started the scan: the join or the rows.
        let (mut seen, wanted) = (Vec::new(), b"event: dashboard");
        while !seen.windows(wanted.len()).any(|part| part == wanted) {
            let read = tokio::time::timeout(Duration::from_secs(10), events.read_buf(&mut seen));
            assert_ne!(read.await.expect("an event").unwrap(), 0);
        }
        drop(events);
        let attention = async |engine: &Whole, id: &str| engine.row(id).await["completionAttention"] == true;
        assert_eq!(b.row(&a.there(&row_id(1))).await["state"], "working");
        of_a.replace(vec![done(1), done(2)]);
        assert!(attention(&a, &row_id(1)).await);
        let both = async || attention(&b, &a.there(&row_id(1))).await && attention(&b, &a.there(&row_id(2))).await;
        polled([&a, &b], "both results on B", both).await;

        // Persistent unread on, the default: the open keeps the row unread and records nothing.
        let saved = |n: u32| {
            let entries = js::parse(&a.home.read(".local/state/asb/board-sync.json")).unwrap()["entries"].take();
            entries[format!("{}:{}", a.id, row_id(n))]["read"]["value"].clone()
        };
        let open = async |n: u32| {
            let (status, reply) = a.post(&route(&row_id(n), "open"), json!({})).await;
            assert_eq!(status, 200, "{reply}");
        };
        open(2).await;
        assert!(attention(&a, &row_id(2)).await);
        assert_eq!(saved(2), Value::Null);
        // Off: the open reads the row on A, and B gets the read.
        assert_eq!(a.post("/api/settings/unread", json!({ "persistentUnread": false })).await.0, 200);
        open(1).await;
        assert!(!attention(&a, &row_id(1)).await);
        assert_eq!(saved(1), "read");
        let is_read = async || !attention(&b, &a.there(&row_id(1))).await;
        polled([&a, &b], "the read of the open on B", is_read).await;
        assert!(attention(&b, &a.there(&row_id(2))).await);
        assert_eq!((a.logs.take(), b.logs.take()), (vec![], vec![]));
        a.stop().await;
        b.stop().await;
    });
}

#[test]
fn the_engine_stops_at_once_while_a_request_to_an_offline_member_is_open() {
    run(async {
        // The address accepts the connection and never answers.
        let member = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
        let port = member.local_addr().unwrap().port();
        let home = Home::new();
        let of = |letter: &str, name: &str| {
            json!({ "machineId": letter.repeat(16), "name": name, "certFingerprint": letter.repeat(64),
            "addresses": [{ "kind": "lan", "address": LOOPBACK }], "port": port, "addedBy": "a".repeat(16), "addedAtMs": 1 })
        };
        let group = json!({ "schema": 1, "groupId": "0123456789abcdef", "self": { "machineId": "a".repeat(16), "name": "self-host" },
            "members": [of("a", "self-host"), of("b", "offline-peer")], "removed": [], "phones": [], "removedPhones": [] });
        home.put("<home>/.config/asb/group.json", &group.to_string(), NOW, 0o600);
        let whole = Whole::new("self-host", home, |_| {}).await;
        let (_socket, _) = tokio::time::timeout(Duration::from_secs(10), member.accept()).await.unwrap().unwrap();
        let start = std::time::Instant::now();
        whole.stop().await;
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    });
}

/// The bridge program is the one of `asb bridge`.
#[test]
fn the_first_engine_after_an_update_installs_the_old_bridge_again_one_time() {
    run(async {
        let build = "b".repeat(40);
        let mut home = Home::new();
        let status = json!({ "codex": [], "claude": { "home": home.at(".claude") }, "claudeHomes": [], "liveReceiverSessions": [],
            "opencode": { "plugin": "installed", "version": "1.1.0", "expectedVersion": "1.2.0", "versionMatches": false,
                "skillCurrent": true, "liveReceiverSessions": [] }, "versions": {} });
        home.put("<home>/status.json", &status.to_string(), NOW, 0o600);
        let program = "#!/bin/sh\necho \"$*\" >> '<home>/calls'\nif [ \"$2\" = status ]; then /bin/cat '<home>/status.json'; fi\n";
        home.put("<home>/bridge.sh", program, NOW, 0o755);
        let saved = json!({ "state": "done", "build": build });
        write_update_state(&home.at(".local/state/asb/update"), &saved.into()).unwrap();
        let installs = |home: &Home| -> Vec<String> {
            home.read("calls").lines().filter(|line| line.starts_with("bridge install")).map(str::to_owned).collect()
        };
        for is_first in [true, false] {
            let whole = Whole::new("desk", home, |options| {
                options.asb.build = build.clone();
                options.asb.build_at_ms = 2_000;
                options.bridge_command = vec![format!("{}/bridge.sh", options.home), "bridge".to_owned()];
            })
            .await;
            whole.engine.finish_update();
            if is_first {
                until("the install", || !installs(&whole.home).is_empty()).await;
                // The check after the install.
                until("the last check", || whole.home.read("calls").lines().last().unwrap().contains("status")).await;
            } else {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            assert_eq!(installs(&whole.home), ["bridge install --opencode"]);
            home = Rc::into_inner(whole.stop().await).unwrap();
        }
    });
}

/// `board.start_usage()` in the start of the engine
#[test]
fn the_engine_makes_the_usage_ledger_ten_minutes_after_its_start() {
    run(async {
        let whole = Whole::new("desk", with_session(), |_| {}).await;
        let file = asb_core::usage::ledger::usage_ledger_path(&whole.home.env(), Platform::Linux, whole.home.path());
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(LEDGER_FIRST_MS as u64 - 1_000)).await;
        tokio::time::resume();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!fs::exists(&file).unwrap());
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(1_000)).await;
        tokio::time::resume();
        until("the ledger", || fs::exists(&file).unwrap()).await;
        whole.stop().await;
    });
}

/// The log line about a damaged backup file comes before the one of the engine that runs.
#[test]
fn the_read_of_the_backup_settings_starts_at_the_start_of_the_usage() {
    // One thread, which does the work with files in the order of its calls.
    let mut builder = tokio::runtime::Builder::new_current_thread();
    let runtime = builder.enable_all().max_blocking_threads(1).build().unwrap();
    let test = async {
        let world = World::of(Home::new(), TestClock::new(), Rc::default(), |home, options| {
            options.usage_backup_file = home.at("usage-backup.json");
        })
        .await;
        let settings =
            |time: &str| json!({ "version": 1, "enabled": true, "time": time, "keep": 7, "folder": "" }).to_string();
        let (file, later) = (world.home.at("usage-backup.json"), settings("04:00"));
        fs::write(&file, settings("03:00")).unwrap();
        world.board.start_usage();
        tokio::task::spawn_blocking(move || fs::write(file, later)).await.unwrap().unwrap();
        assert_eq!(world.client.get("/api/usage/backup").await.json()["time"], "03:00");
        world.board.stop_usage().await;
        world.stop().await;
    };
    runtime.block_on(tokio::task::LocalSet::new().run_until(test));
}

/// The first steps of the stop.
#[test]
fn a_stop_saves_the_usage_ledger_and_then_the_reader_positions_before_it_ends_the_tray() {
    run(async {
        let whole = Whole::new("desk", with_session(), |_| {}).await;
        whole.dashboard().await;
        let (engine, steps) = (&whole.engine, RefCell::new(vec![whole.engine.stop_step()]));
        let positions = whole.home.at(".cache/asb/readers/positions.json");
        let mut stop = std::pin::pin!(engine.stop(async {
            assert!(fs::exists(&positions).unwrap());
            steps.borrow_mut().push(engine.stop_step());
        }));
        std::future::poll_fn(|context| {
            let state = stop.as_mut().poll(context);
            steps.borrow_mut().push(engine.stop_step());
            state
        })
        .await
        .unwrap();
        let mut steps = steps.take();
        steps.dedup();
        // A step that ends at once is not in the list.
        let order = ["startup", "usage ledger save", "reader positions save", "tray stop"];
        let before_tray = steps.iter().take_while(|step| **step != "tray stop").chain(["tray stop"].iter());
        assert!(before_tray.is_sorted_by_key(|step| order.iter().position(|name| name == step).unwrap()), "{steps:?}");
        assert_eq!(steps.last(), Some(&"none"));
    });
}

/// The next engine takes the records of the last one. The record gets another model, which the log
/// does not have.
#[test]
fn the_next_engine_reads_a_log_that_did_not_change_from_the_saved_reader_positions() {
    run(async {
        let whole = Whole::new("desk", with_session(), |_| {}).await;
        let model = async |whole: &Whole| whole.row(LOCAL_ROW).await["model"].clone();
        assert_eq!(model(&whole).await, "claude-made-up-5");
        let file = whole.home.at(".cache/asb/readers/positions.json");
        until("the save after the scan", || fs::exists(&file).unwrap()).await;
        let home = Rc::into_inner(whole.stop().await).unwrap();
        let saved = fs::read_to_string(&file).unwrap();
        assert!(saved.contains("claude-made-up-5"), "{saved}");
        fs::write(&file, saved.replace("claude-made-up-5", "claude-made-up-7")).unwrap();
        let whole = Whole::new("desk", home, |_| {}).await;
        assert_eq!(model(&whole).await, "claude-made-up-7");
        whole.stop().await;
    });
}
