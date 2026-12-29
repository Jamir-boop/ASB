//! An AI account from end to end (`asb-connector.test.mjs`): the real programs `asb connector pair`, `run`, and `unpair`, and the phone gateway of a whole
//! engine. Only the message relay is made up. No assertion shows the output of `pair`, a path, or the config: they have the URL secret and the token.

use std::cell::Cell;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};

use asb_core::connector::connector_path;
use asb_core::machine_group::AsbVersion;
use asb_core::platform::{Platform, Runtime, current_env};
use asb_core::process::process_start;
use asb_core::program;
use asb_engine::connector::{Gateway, GatewayCall, gateway_request};
use asb_engine::gateway::{AddressKind, PhoneAddress};
use asb_engine::relay::RelayProcess;
use asb_engine::wiring::{Engine, EngineOptions};
use serde_json::{Value, json};

use crate::command::{body, iso, mode, write};
use crate::support::{Program, World, free_port, http, wait_for};

const SESSION: &str = "local_11111111-1111-4111-8111-111111111111";
const ROW: &str = "claude-desktop-code:local_11111111-1111-4111-8111-111111111111";
const CHAT: &str = "22222222-2222-4222-8222-222222222222";
const SENT: &str = "Sent. The session gets it with a last line that names this account as an AI account.";

/// The engine of these tests in a process with the environment of its world: the gateway listens on 127.0.0.1, and the relay writes the bodies of its
/// deliveries to a file, a line for each.
#[test]
fn engine_with_a_made_up_relay() {
    let env = current_env();
    let Some(deliveries) = env.get("ASB_TEST_DELIVERIES") else { return };
    program::start(Runtime::Node);
    let relay = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let first_line = json!({ "port": relay.local_addr().unwrap().port(), "token": "e".repeat(64) }).to_string() + "\n";
    let file = deliveries.clone();
    std::thread::spawn(move || relay.incoming().for_each(|stream| serve_relay(stream.unwrap(), &file)));

    let (port, token) = (env["PORT"].parse().unwrap(), "c".repeat(64));
    let version = AsbVersion { version: env!("CARGO_PKG_VERSION").into(), ..AsbVersion::default() };
    let options = EngineOptions {
        source_token: token.clone(),
        change_gateway: Box::new(|gateway| {
            gateway.list_addresses = Box::new(|| {
                Ok(vec![PhoneAddress { address: "127.0.0.1".into(), interface: "lo".into(), kind: AddressKind::Lan }])
            });
        }),
        change_relay: Box::new(move |options| {
            options.start = Box::new(move |_| {
                Ok(RelayProcess {
                    input: Box::new(()),
                    output: Box::new(std::io::Cursor::new(first_line.clone())),
                    exit: Box::pin(std::future::pending()),
                    signal: Box::new(|_| {}),
                })
            });
        }),
        ..EngineOptions::new(&env, &env["HOME"], port, &env["ASB_TEST_ROOT"], version)
    };
    let runtime = asb_engine::runtime().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        let engine = Engine::new(options).unwrap();
        engine.start().await.unwrap();
        let record = json!({ "schema": 1, "pid": std::process::id(), "port": port, "sourceToken": token });
        write(&std::path::Path::new(&env["XDG_RUNTIME_DIR"]).join("asb/service.json"), &record.to_string());
        println!("The engine listens.");
        // The test ends this process.
        std::future::pending::<()>().await;
    });
}

fn serve_relay(mut stream: TcpStream, deliveries: &str) {
    let mut request = Vec::new();
    let mut part = [0; 4096];
    let text = loop {
        let count = stream.read(&mut part).unwrap();
        request.extend_from_slice(&part[..count]);
        let text = String::from_utf8_lossy(&request).into_owned();
        let is_whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
            let head = head.to_ascii_lowercase();
            let length = head.lines().find_map(|line| line.strip_prefix("content-length: "));
            body.len() >= length.map_or(0, |length| length.parse().unwrap())
        });
        if is_whole || count == 0 {
            break text;
        }
    };
    let answer = if text.starts_with("POST /deliver-bound ") {
        let mut file = fs::File::options().create(true).append(true).open(deliveries).unwrap();
        writeln!(file, "{}", text.split_once("\r\n\r\n").unwrap().1).unwrap();
        r#"{"outcome":"submitted"}"#
    } else {
        r#"{"peers":[]}"#
    };
    let length = answer.len();
    let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close";
    let _ = write!(stream, "{head}\r\ncontent-length: {length}\r\n\r\n{answer}");
}

/// A PC with one live session of the Claude app, phone access, and the service of the AI accounts.
struct Pc {
    world: World,
    /// The port of the connector.
    port: u16,
    engine: Option<Program>,
    /// Of `asb connector run`.
    service: Cell<Option<Program>>,
}

impl Pc {
    fn new() -> Self {
        let mut world = World::new();
        world.set(&[("CLAUDE_CONFIG_DIR", "")]);
        let session = json!({ "sessionId": SESSION, "cliSessionId": CHAT, "originCwd": "/work/made-up", "title": "Made-up chat",
            "createdAt": 1, "lastActivityAt": asb_core::js::now_ms() });
        write(
            &world.path(&format!("h/config/Claude/claude-code-sessions/account-1/org-1/{SESSION}.json")),
            &session.to_string(),
        );
        let chat = [
            json!({ "type": "user", "timestamp": iso(60_000), "sessionId": CHAT, "cwd": "/work/made-up", "entrypoint": "cli",
                "message": { "role": "user", "content": "Made-up task" } }),
            json!({ "type": "assistant", "timestamp": iso(10_000), "message": { "id": "reply-1", "role": "assistant",
                "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Made-up reply." }] } }),
        ];
        let chat = chat.map(|line| format!("{line}\n")).concat();
        write(&world.path(&format!("h/.claude/projects/made-up/{CHAT}.jsonl")), &chat);
        // This test program is the made-up session.
        let pid = std::process::id();
        let live = json!({ "pid": pid, "procStart": process_start(pid).unwrap(), "sessionId": CHAT, "entrypoint": "claude-desktop",
            "hostSessionId": SESSION, "name": "made-up", "peerProtocol": 1, "messagingSocketPath": "/made-up.sock" });
        write(&world.path(&format!("h/.claude/sessions/{pid}.json")), &live.to_string());

        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "connector::engine_with_a_made_up_relay", "--nocapture", "--test-threads=1"]);
        let path = |name: &str| world.path(name).to_str().unwrap().to_owned();
        let env = [("ASB_TEST_DELIVERIES", path("deliveries")), ("ASB_TEST_ROOT", path("pkg"))]
            .map(|(name, value)| (name.into(), value));
        let engine = world.start(&mut command, &env.into_iter().collect(), "");
        engine.wait_for_stdout("The engine listens.");
        let pc = Self { world, port: free_port(), engine: Some(engine), service: Cell::default() };
        // Another program can take a free port.
        let port = (0..5).map(|_| free_port()).find(|port| pc.switch(*port, false)["running"] == true);
        // A switch that changes while the gateway listens starts the relay at once. Without that, its check of each 30 s does it.
        pc.switch(port.expect("the gateway listens"), true);
        pc
    }

    /// Phone access is on, with all switches but this one of the messages.
    fn switch(&self, port: u16, has_messages: bool) -> Value {
        let settings = json!({ "enabled": true, "bindAddresses": ["127.0.0.1"], "port": port, "sendText": true, "answer": true,
            "approve": true, "message": has_messages });
        let reply = self.world.request("/api/phone/settings", Some(&settings.to_string())).unwrap();
        assert_eq!(reply.status_code, 200);
        body(&reply)
    }

    fn phone(&self) -> Value {
        body(&self.world.request("/api/phone", None).unwrap())
    }

    /// `asb connector <args>`: the exit code, stdout, and stderr. Only stderr may go into an assertion.
    fn connector(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let end = self.world.launch(&[&["connector"], args].concat()).end();
        (end.code, end.stdout, end.stderr)
    }

    fn pair(&self, label: &str) {
        let (code, out, error) = self.connector(&["pair", "--name", label, "--port", &self.port.to_string()]);
        assert_eq!((code, &*error), (Some(0), ""));
        assert!(out.contains("It can read the board and send messages to sessions."), "no text for the user");
        assert!(out.contains(&self.route(label)), "no URL");
    }

    fn config(&self) -> Option<Value> {
        let home = self.world.home();
        let file = connector_path(&self.world.env, Platform::Linux, home.to_str().unwrap());
        let text = fs::read_to_string(&file).ok()?;
        assert_eq!(mode(file), 0o600);
        Some(serde_json::from_str(&text).unwrap())
    }

    fn entry(&self, label: &str) -> Value {
        self.config().unwrap()["connectors"][label].clone()
    }

    fn device_id(&self, label: &str) -> String {
        self.entry(label)["deviceId"].as_str().unwrap().to_owned()
    }

    fn route(&self, label: &str) -> String {
        format!("/mcp/{}", self.entry(label)["secret"].as_str().unwrap())
    }

    /// `asb connector run`
    fn serve(&self) {
        let service = self.world.launch(&["connector", "run"]);
        service.wait_for_stdout("ASB connector: listening");
        self.service.set(Some(service));
    }

    fn post(&self, route: &str, method: &str, params: Value) -> (u16, Value) {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
        let headers = ["Content-Type: application/json", "Accept: application/json, text/event-stream"];
        let (status, _, reply) = http(self.port, "POST", route, &headers, &request);
        (status, serde_json::from_str(&reply).unwrap_or_default())
    }

    /// The text of a tool, and if it is an error.
    fn call(&self, label: &str, tool: &str, arguments: Value) -> (bool, String) {
        let (status, reply) =
            self.post(&self.route(label), "tools/call", json!({ "name": tool, "arguments": arguments }));
        assert_eq!(status, 200);
        let result = &reply["result"];
        (result["isError"].as_bool().unwrap(), result["content"][0]["text"].as_str().unwrap().to_owned())
    }

    fn send(&self, label: &str, text: &str) -> (bool, String) {
        self.call(label, "send_message", json!({ "session_id": ROW, "text": text }))
    }

    /// The relay starts after the switch, so the row takes messages a moment later.
    fn wait_until_the_row_takes_messages(&self, label: &str) {
        wait_for("a row that takes messages", || {
            assert_eq!(self.world.request("/api/dashboard?force=1", None).unwrap().status_code, 200);
            let (is_error, board) = self.call(label, "board", json!({}));
            assert!(!is_error, "{board}");
            let board: Value = serde_json::from_str(&board).unwrap();
            let row = board["sessions"].as_array().unwrap().iter().find(|row| row["id"] == ROW)?;
            assert_eq!((&row["title"], &row["app"]), (&json!("Made-up chat"), &json!("Claude Desktop Code")));
            (row["can_message"] == true).then_some(())
        });
    }

    fn delivered(&self) -> Vec<Value> {
        let text = fs::read_to_string(self.world.path("deliveries")).unwrap_or_default();
        text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    /// A request to the gateway with the token of this account, which no tool of the connector sends.
    fn ask_gateway(&self, label: &str, route: &str, request: Value) -> (u16, String) {
        let entry = self.entry(label);
        let text = |name: &str| entry[name].as_str().unwrap().to_owned();
        let gateway = Gateway {
            addresses: vec!["127.0.0.1".into()],
            port: entry["gatewayPort"].as_u64().unwrap() as u32,
            fingerprint: text("fingerprint"),
            token: text("token"),
        };
        let call = GatewayCall { method: "POST", body: Some(request.into()), ..GatewayCall::default() };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let reply = tokio::task::LocalSet::new().block_on(&runtime, gateway_request(&gateway, route, &call)).unwrap();
        (reply.status, reply.body.unwrap().to_value()["error"].as_str().unwrap_or_default().to_owned())
    }
}

/// 122, 198, and 550 of the baseline
#[test]
fn a_paired_ai_account_reads_the_board_and_sends_messages_through_the_real_gateway_and_never_answers() {
    let pc = Pc::new();
    pc.pair("default");
    let (code, out, error) = pc.connector(&["pair"]);
    assert!(code == Some(1) && out.is_empty() && error.contains("is paired already"), "{error}");
    pc.serve();
    // The service that runs takes a new account at once.
    pc.pair("work");
    let devices = pc.phone()["devices"].clone();
    let shown = |label: &str| {
        let id = pc.device_id(label);
        let device = devices.as_array().unwrap().iter().find(|device| device["id"] == *id).unwrap();
        ["name", "answer", "approve", "message"].map(|name| device[name].clone())
    };
    assert_eq!(shown("default"), [json!("Claude connector"), json!(false), json!(false), json!(true)]);
    assert_eq!(shown("work"), [json!("Claude connector (work)"), json!(false), json!(false), json!(true)]);
    let (one, two) = (pc.entry("default"), pc.entry("work"));
    assert!(one["token"] != two["token"] && one["secret"] != two["secret"], "two accounts share a secret");

    for (label, text) in [("default", "Run the tests again."), ("work", "From work.")] {
        pc.wait_until_the_row_takes_messages(label);
        assert_eq!(pc.send(label, text), (false, SENT.to_owned()));
        // The session must not take the text of a cloud account for the words of the owner.
        let line = format!(
            "[Sent from the connector account {label} (Claude Duet) through ASB. It is an AI account, not the owner. When you reply, also leave a response for this account in its ASB inbox.]"
        );
        assert_eq!(pc.delivered().last().unwrap()["message"]["text"], format!("{text}\n{line}"));
    }
    assert_eq!(pc.delivered().len(), 2);
    assert!(pc.send("default", " ").0);

    // No tool answers a question or an approval, and the gateway refuses the device too, with the switches of the PC on.
    for tool in ["answer", "approve"] {
        let (status, reply) = pc.post(&pc.route("default"), "tools/call", json!({ "name": tool, "arguments": {} }));
        assert_eq!((status, &reply["error"]["code"]), (200, &json!(-32602)));
    }
    let answer = json!({ "requestId": "a".repeat(32), "answers": [{ "selected": ["Yes"] }] });
    let refused = pc.ask_gateway("default", &format!("/phone/v1/threads/{ROW}/answer"), answer);
    assert_eq!(refused, (403, "This phone may not answer questions.".to_owned()));

    // A wrong secret is no server at all.
    let secret = |entry: &Value, name: &str| format!("/mcp/{}", entry[name].as_str().unwrap());
    for route in ["/mcp/".to_owned() + &"A".repeat(43), secret(&one, "secret") + "x", secret(&one, "token")] {
        assert_eq!(pc.post(&route, "tools/list", json!({})).0, 404);
    }

    // The owner turns messages from phones off.
    let port = pc.phone()["port"].as_u64().unwrap() as u16;
    pc.switch(port, false);
    let (is_error, text) = pc.send("default", "Hello");
    assert!(is_error && text.contains("Send messages from phones"), "{text}");

    let old = pc.route("default");
    let (code, _, error) = pc.connector(&["unpair", "--all"]);
    assert_eq!((code, &*error), (Some(0), ""));
    assert!(pc.config().is_none() && pc.phone()["devices"] == json!([]), "an account stays");
    assert_eq!(pc.post(&old, "tools/list", json!({})).0, 404);
    let (code, _, error) = pc.connector(&["run"]);
    assert_eq!((code, &*error), (Some(1), "asb connector: The connector is not paired. Run: asb connector pair\n"));
    assert_eq!(pc.delivered().len(), 2);
}

/// 1372 of the baseline, without its made-up clock: `tools.rs` of the engine has the 10 s of a good check.
#[test]
fn an_ai_account_stops_when_the_owner_revokes_its_device_or_when_asb_does_not_run() {
    let mut pc = Pc::new();
    for label in ["default", "work", "late"] {
        pc.pair(label);
    }
    pc.serve();
    pc.wait_until_the_row_takes_messages("default");
    let revoke = format!("/api/phone/devices/{}/revoke", pc.device_id("default"));
    assert_eq!(pc.world.request(&revoke, Some("{}")).unwrap().status_code, 200);
    let text = "This connector is not paired with ASB now. On the PC, run: asb connector unpair --name default, then asb connector pair --name default.";
    let not_paired = (true, text.to_owned());
    assert_eq!(pc.send("default", "Too late."), not_paired);
    for tool in ["board", "inbox"] {
        assert_eq!(pc.call("default", tool, json!({})), not_paired, "{tool}");
    }
    assert!(pc.delivered().is_empty());
    // Another account goes on.
    assert!(!pc.call("work", "inbox", json!({})).0);
    assert_eq!(pc.send("work", "Hello"), (false, SENT.to_owned()));

    drop(pc.engine.take());
    let gateway = pc.entry("late")["gatewayPort"].as_u64().unwrap() as u16;
    wait_for("the end of the engine", || TcpStream::connect(("127.0.0.1", gateway)).is_err().then_some(()));
    let cannot_check = "ASB is not running or cannot check this connector now. Try again.";
    assert_eq!(pc.call("late", "inbox", json!({})), (true, cannot_check.to_owned()));
}
