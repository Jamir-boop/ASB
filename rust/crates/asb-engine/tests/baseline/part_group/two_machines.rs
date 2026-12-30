//! Whole machines on `127.0.0.1`: the group behind the real gateway, with TLS between them. The same life runs with two and three groups of this port, and
//! with a group of 1.26.0 on one side (`fixtures/run-machine-group.mjs`). That needs Node.js and the baseline:
//! `ASB_BASELINE=<baseline folder> cargo test -p asb-engine --test baseline two_machines -- --ignored`.

use std::process::Stdio;

use asb_core::phone_files::ClaimedFile;
use asb_core::platform::Platform;
use asb_core::process::start_with;
use asb_engine::gateway::{
    AddressKind, Device, Gateway, GatewayOptions, PeerRoutes, PhoneAddress, PhoneEvents, phone_settings_path,
};
use asb_engine::http::{Bytes, Call, Limits, Security, Target, send, tls};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::machine_peers::{board_of, claude, local, member_row_id, row_id, uuid};
use super::*;
use crate::http::{free_port, identity};
use crate::support::{env, short_folder};

const LOOPBACK: &str = "127.0.0.1";
const VERSION: &str = "1.26.0";
const POLLS: [u64; 6] = [2000, 5000, 10_000, 30_000, 60_000, 0];

/// The phones of the gateway go to the group.
struct Events(MachineGroup);

impl PhoneEvents for Events {
    fn phone_paired(&self, device: Rc<Device>) -> LocalFuture<()> {
        let group = self.0.clone();
        Box::pin(async move { group.phone_paired((&*device).into()).await })
    }

    fn phone_revoked(&self, id: String) -> LocalFuture<()> {
        let group = self.0.clone();
        Box::pin(async move { group.phone_revoked(&id).await })
    }
}

/// The variables of a made-up home.
fn home_of(folder: &TempDir) -> Vec<(&'static str, String)> {
    let home = folder.path().to_str().unwrap().to_owned();
    let part = |name: &str| format!("{home}/{name}");
    vec![
        ("XDG_CONFIG_HOME", part("config")),
        ("XDG_STATE_HOME", part("state")),
        ("XDG_RUNTIME_DIR", part("runtime")),
        ("PATH", std::env::var("PATH").unwrap()),
        ("HOME", home),
    ]
}

/// A machine with this port.
struct Port {
    group: MachineGroup,
    gateway: Gateway,
    server: Rc<TestServer>,
    timers: Rc<TestTimers>,
    logs: Rc<RefCell<Vec<String>>>,
}

impl Port {
    async fn start(folder: &TempDir, name: &str, threads: &Value) -> Self {
        let variables = home_of(folder);
        let variables: Vec<(&str, &str)> = variables.iter().map(|(name, value)| (*name, &**value)).collect();
        let (env, home) = (env(&variables), folder.path().to_str().unwrap());
        let timers = TestTimers::new(&Arc::new(AtomicI64::new(js::now_ms())));
        let logs: Rc<RefCell<Vec<String>>> = Rc::default();
        let lines = logs.clone();
        let version = AsbVersion { version: VERSION.into(), ..AsbVersion::default() };
        let group = MachineGroup::new(GroupOptions {
            address_ok: |_, _| true,
            log: Box::new(move |line| lines.borrow_mut().push(line.to_owned())),
            timers: timers.clone(),
            ..GroupOptions::new(&at(folder, "config/asb/group.json"), version, name)
        });
        let options = GatewayOptions {
            list_addresses: Box::new(|| {
                Ok(vec![PhoneAddress { address: LOOPBACK.into(), interface: "lo".into(), kind: AddressKind::Lan }])
            }),
            peer: Some(Rc::new(group.clone())),
            events: Rc::new(Events(group.clone())),
            ..GatewayOptions::new(9, VERSION, name, env.clone(), home)
        };
        assert_eq!(options.settings_path, phone_settings_path(&env, Platform::CURRENT, home));
        let gateway = Gateway::new(options).unwrap();
        group.set_gateway(Rc::new(gateway.clone()));
        let (name, threads) = (name.to_owned(), threads.as_array().unwrap().clone());
        let server = TestServer::of(&group, move || {
            let mut board = board_of(
                asb_core::activity::messages::Machine { machine_id: String::new(), name: name.clone() },
                &threads,
                js::now_ms(),
            );
            for row in &mut board.threads {
                row.set("chat", true);
                row.set("canMessage", true);
            }
            board
        });
        gateway.start().await.unwrap();
        Self { group, gateway, server, timers, logs }
    }

    async fn listen(&self, port: u16) -> bool {
        let settings = json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": port, "sendText": true, "answer": true,
            "approve": true, "message": true });
        self.gateway.update_settings(settings.into()).await.unwrap().running
    }

    /// Each poller waits with three timers.
    async fn idle(&self) {
        until("the end of the polls", || self.timers.delays().len() == 3 * self.group.pollers().len()).await;
    }

    async fn step(&self, step: &Value) -> Value {
        let text = |name: &str| str(&step[name]);
        let row = |board: &Board| super::machine_peers::row(board, text("id")).clone();
        let device =
            || PeerDevice { id: str(&step["device"]["id"]).to_owned(), name: str(&step["device"]["name"]).into() };
        let refused = |error: HttpError, suggestion: Option<String>| json!({ "error": [error.status_code, error.message, suggestion] });
        let of = |result: Result<Value, HttpError>| result.unwrap_or_else(|error| refused(error, None));
        let reply = |reply: PeerReply| json!({ "status": reply.status, "body": reply.body.to_value() });
        match text("do") {
            "invite" => of(self.group.invite().await.map(|invitation| invitation.link.into())),
            "join" => match self.group.join_group(text("link"), text("name")).await {
                Ok(group_id) => group_id.into(),
                Err(GroupError { status_code, message, suggestion }) => {
                    refused(HttpError::new(status_code, message.to_string_lossy()), suggestion)
                }
            },
            "poll" => {
                self.idle().await;
                self.timers.fire_all(&POLLS).await;
                self.idle().await;
                status(&self.group).await
            }
            "status" => status(&self.group).await,
            "board" => {
                let board = self.server.scan();
                let mut value = js::parse(&board.to_json()).unwrap();
                let rows = board.threads.iter().map(|row| {
                    let requests = row.hidden.member_requests.iter().map(|request| request.to_value());
                    with(&Value::Object(row.fields.clone()), json!({ "requests": requests.collect::<Value>() }))
                });
                value["rows"] = rows.collect();
                value
            }
            "phone" => {
                let device = &step["device"];
                let field = |name: &str| str(&device[name]).to_owned();
                let phone =
                    PairedPhone { id: field("id"), name: (&*field("name")).into(), token_hash: field("tokenSha256") };
                self.group.phone_paired(phone).await;
                Value::Null
            }
            "answer" => {
                let row = row(&self.server.scan());
                reply(self.group.answer_member(&row, step["answer"].clone().into(), Some(device())).await)
            }
            "message" => {
                let row = row(&self.server.scan());
                let files = step["files"].as_array().unwrap().iter().map(|file| ClaimedFile {
                    file_id: String::new(),
                    name: str(&file["name"]).into(),
                    size: file["size"].as_u64().unwrap(),
                    path: str(&file["path"]).into(),
                });
                let (id, message) = (text("messageId"), text("text").into());
                reply(self.group.send_phone_message(&row, id, message, device(), files.collect(), false).await)
            }
            "fetch" => match self.group.fetch_from(text("machineId"), text("route"), |call| call).await {
                Ok(reply) => json!({ "status": reply.status, "body": reply.body.to_value() }),
                Err(error) => refused(HttpError::new(500, error.message), None),
            },
            "activity" => {
                let members = self.group.activity(Period::Days7).await;
                let member = |member: &MemberReport| {
                    let state = if member.is_online { "online" } else { "offline" };
                    json!([member.name, state, js::number(member.usage().scan.unwrap().files)])
                };
                members.iter().map(member).collect()
            }
            "move" => self.listen(step["port"].as_u64().unwrap() as u16).await.into(),
            "remove" => of(self.group.remove(text("machineId")).await.map(|status| status.json.to_value())),
            "leave" => of(self.group.leave_group().await.map(|()| Value::Null)),
            "calls" => self.server.calls.take().into(),
            "logs" => self.logs.take().into(),
            other => panic!("{other}"),
        }
    }
}

/// A machine with 1.26.0.
struct Old {
    _child: Child,
    pipes: tokio::sync::Mutex<(ChildStdin, Lines<BufReader<ChildStdout>>)>,
}

impl Old {
    async fn read(stdout: &mut Lines<BufReader<ChildStdout>>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(20), stdout.next_line()).await.expect("an answer in 20 s");
        js::parse(&line.unwrap().expect("the baseline ended")).unwrap()
    }

    async fn start(folder: &TempDir, name: &str, port: u16, threads: &Value) -> (Self, Value) {
        let baseline = std::env::var("ASB_BASELINE").expect("set ASB_BASELINE");
        let mut command = Command::new("node");
        command.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/run-machine-group.mjs"));
        command.args([&*baseline, name, &port.to_string(), &threads.to_string()]);
        command.env_clear().envs(home_of(folder)).kill_on_drop(true);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = start_with(&mut command, Command::as_std_mut, Command::spawn).unwrap();
        let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let mut stdout = BufReader::new(stdout).lines();
        let hello = Self::read(&mut stdout).await;
        (Self { _child: child, pipes: (stdin, stdout).into() }, hello)
    }

    async fn step(&self, step: &Value) -> Value {
        let (stdin, stdout) = &mut *self.pipes.lock().await;
        stdin.write_all(format!("{step}\n").as_bytes()).await.unwrap();
        Self::read(stdout).await
    }
}

enum Kind {
    Port(Port),
    Old(Box<Old>),
}

struct Machine {
    kind: Kind,
    folder: TempDir,
    id: String,
}

impl Machine {
    async fn start(is_old: bool, name: &str, threads: Value) -> Self {
        let folder = short_folder();
        for _ in 0..5 {
            let port = free_port().await;
            let (kind, is_running, id) = if is_old {
                let (old, hello) = Old::start(&folder, name, port, &threads).await;
                (Kind::Old(Box::new(old)), hello["isRunning"] == true, str(&hello["machineId"]).to_owned())
            } else {
                let machine = Port::start(&folder, name, &threads).await;
                let is_running = machine.listen(port).await;
                machine.group.start().await.unwrap();
                let id = machine.gateway.identity().await;
                (Kind::Port(machine), is_running, id)
            };
            // Something else can take the port.
            if is_running {
                return Self { kind, folder, id };
            }
        }
        panic!("no free port");
    }

    async fn run(&self, name: &str, step: Value) -> Value {
        let step = with(&step, json!({ "do": name }));
        match &self.kind {
            Kind::Port(port) => port.step(&step).await,
            Kind::Old(old) => old.step(&step).await,
        }
    }

    async fn ask(&self, name: &str) -> Value {
        self.run(name, json!({})).await
    }

    async fn join(&self, link: &Value, name: &str) -> Value {
        self.run("join", json!({ "link": link, "name": name })).await
    }

    /// Polls until `is_there` holds for the status.
    async fn poll_until(&self, what: &str, is_there: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..5 {
            let status = self.ask("poll").await;
            if is_there(&status) {
                return status;
            }
        }
        panic!("{what}");
    }

    async fn row(&self, id: &str) -> Value {
        let board = self.ask("board").await;
        board["rows"].as_array().unwrap().iter().find(|row| row["id"] == id).cloned().unwrap_or_default()
    }

    /// `group.json`
    fn saved(&self) -> Option<Value> {
        js::parse(&fs::read_to_string(at(&self.folder, "config/asb/group.json")).ok()?).ok()
    }

    fn row_id_of(&self, n: u32) -> String {
        member_row_id(n).replacen(&id("b"), &self.id, 1)
    }
}

/// `value` of each member of a status or of a saved group.
fn members(value: &Value, name: &str) -> Value {
    value["members"].as_array().unwrap().iter().map(|member| member[name].clone()).collect()
}

fn is_online(status: &Value, count: usize) -> bool {
    members(status, "online") == json!(vec![true; count])
}

/// The life of a group: invite, join, polls, rows, a phone, an answer, a chat, a message with a file, another port, remove, and leave.
async fn life(is_a_old: bool, is_b_old: bool) {
    let now = js::now_ms();
    let message = |from: String, ago: i64| json!([{ "from": from, "atMs": now - ago }]);
    let session = json!({ "title": "A task", "updatedAtMs": now - 1000, "cliSessionId": uuid(901), "incomingMessages": message(uuid(950), 10_000) });
    let a = Machine::start(is_a_old, "engine-a", json!([claude(1, session)])).await;
    let working = json!({ "title": "B task", "updatedAtMs": now - 1000, "cliSessionId": uuid(950), "lifecycleRunning": true,
        "agentStartedAtMs": now - 5000, "agentActivityAtMs": now - 1000, "latestLifecycleAtMs": now - 1000 });
    let b = Machine::start(is_b_old, "engine-b", json!([claude(5, working)])).await;
    let status = a.ask("status").await;
    assert_eq!(
        json!([status["groupId"], status["self"]["machineId"], status["self"]["name"]]),
        json!(["", a.id, "engine-a"])
    );

    let link = a.ask("invite").await;
    let bad = b.join(&json!("asb://join?v=1"), "").await;
    assert_eq!(bad, json!({ "error": [400, "This join link is not valid.", null] }));
    let joined = b.join(&link, "engine-b").await;
    assert_eq!(joined, a.ask("status").await["groupId"]);
    assert_eq!(b.join(&link, "engine-b").await, json!({ "error": [409, "Leave the current group first.", null] }));
    for machine in [&a, &b] {
        let status = machine.poll_until("both online", |status| is_online(status, 2)).await;
        assert_eq!(members(&status, "name"), json!(["engine-a", "engine-b"]));
        assert_eq!(members(&status, "asbVersion"), json!([VERSION, VERSION]));
    }

    // The session of B is a remote card on A, and a message joins the two.
    let remote_id = b.row_id_of(5);
    let board = a.ask("board").await;
    let row = a.row(&remote_id).await;
    let names = ["remote", "machineName", "machineId", "canOpen", "appDeepLink", "state", "title", "globalId", "chat"];
    let shown: Value = names.iter().map(|name| row[*name].clone()).collect();
    let global_id = format!("{}:{}", b.id, row_id(5));
    assert_eq!(shown, json!([true, "engine-b", b.id, false, "", "working", "B task", global_id, true]));
    assert_eq!(board["messages"], json!([{ "from": remote_id, "to": row_id(1), "atMs": now - 10_000 }]));
    assert_eq!(board["refreshIntervalMs"], 2000);

    // A phone of A: B gets it with the next group, and sends its flags to the group.
    let phone = json!({ "id": "abcdefabcdef", "name": "Pixel", "tokenSha256": pin("f"), "createdAtMs": 1 });
    a.run("phone", json!({ "device": phone })).await;
    b.poll_until("the phone on B", |status| {
        status["phones"] == json!([{ "deviceId": "abcdefabcdef", "name": "Pixel" }])
    })
    .await;
    let without_own = |machine: &Machine| without(&machine.saved().unwrap(), &["self"]);
    assert_eq!(without_own(&a), without_own(&b));
    a.ask("poll").await;
    let device = json!({ "id": "abcdefabcdef", "name": "Pixel" });
    let answer = json!({ "requestId": "1".repeat(32), "answers": [{ "selected": ["Yes 😀"] }] });
    let reply = a.run("answer", json!({ "id": remote_id, "answer": answer, "device": device })).await;
    assert_eq!(reply, json!({ "status": 200, "body": { "answered": true } }));
    let file = at(&a.folder, "notes 😀.txt");
    fs::write(&file, "made-up notes").unwrap();
    let files = json!([{ "path": file, "name": "notes 😀.txt", "size": 13 }]);
    let sent =
        json!({ "id": remote_id, "messageId": "2".repeat(32), "text": "Hello", "device": device, "files": files });
    let reply = a.run("message", sent).await;
    assert_eq!(reply, json!({ "status": 200, "body": { "sent": true } }));
    let calls = b.ask("calls").await;
    assert_eq!(calls[0], json!([row_id(5), answer, device]));
    let file_id = str(&calls[1][3][0]);
    let owner = format!("{}:abcdefabcdef", pin_of(&a));
    assert_eq!(calls[1], json!([row_id(5), "2".repeat(32), "Hello", [file_id], device, owner, false]));
    assert_eq!(
        fs::read_to_string(at(&b.folder, &format!("state/asb/phone-files/{file_id}/notes 😀.txt"))).unwrap(),
        "made-up notes"
    );
    let route = format!("/peer/v1/chat?threadId=claude-desktop-code%3A{}", local(5));
    let chat = a.run("fetch", json!({ "machineId": b.id, "route": route })).await;
    assert_eq!(chat, json!({ "status": 200, "body": { "api": 1, "threadId": row_id(5), "more": true, "turns": [] } }));
    assert_eq!(a.ask("activity").await, json!([["engine-b", "online", 2]]));

    // B moves to another port: A cannot reach it until the next hello of B.
    let port = free_port().await;
    assert_eq!(b.run("move", json!({ "port": port })).await, true);
    a.poll_until("the new port of B on A", |status| !is_online(status, 2)).await;
    b.ask("poll").await;
    assert_eq!(members(&a.saved().unwrap(), "port")[1], port);
    a.poll_until("B online again", |status| is_online(status, 2)).await;

    // A third machine joins, and A removes it. It learns that at its next poll.
    let c = Machine::start(is_b_old, "engine-c", json!([])).await;
    let link = a.ask("invite").await;
    let taken = json!({ "error": [409, "Another machine in the group has this name.", "Engine-A-2"] });
    assert_eq!(c.join(&link, "Engine-A").await, taken);
    c.join(&link, "").await;
    c.poll_until("A on C", |status| members(status, "online")[0] == true).await;
    let own = a.run("remove", json!({ "machineId": a.id })).await;
    assert_eq!(own, json!({ "error": [409, "Use asb group leave to leave the group.", null] }));
    let removed = a.run("remove", json!({ "machineId": c.id })).await;
    assert_eq!(members(&removed, "name"), json!(["engine-a", "engine-b"]));
    c.poll_until("C leaves", |status| status["groupId"] == "").await;
    assert_eq!(
        (c.saved(), c.ask("logs").await),
        (None, json!(["ASB: this machine was removed from the machine group."]))
    );

    // B leaves: A gets the leave and drops B; B keeps its certificate.
    assert_eq!(b.ask("leave").await, Value::Null);
    let status = b.ask("status").await;
    assert_eq!((b.saved(), &status["groupId"], &status["self"]["machineId"]), (None, &json!(""), &json!(b.id)));
    let saved = a.saved().unwrap();
    let mut gone: Vec<&str> = saved["removed"].as_array().unwrap().iter().map(|item| str(&item["machineId"])).collect();
    gone.sort_unstable();
    let mut wanted = [&*b.id, &*c.id];
    wanted.sort_unstable();
    assert_eq!(gone, wanted);
    assert_eq!(members(&a.ask("status").await, "name"), json!(["engine-a"]));
    assert_eq!(a.row(&remote_id).await, Value::Null);
    assert_eq!([a.ask("logs").await, b.ask("logs").await], [json!([]), json!([])]);
}

/// The fingerprint of the certificate of this machine.
fn pin_of(machine: &Machine) -> String {
    let saved = machine.saved().unwrap();
    let own = saved["members"].as_array().unwrap().iter().find(|member| member["machineId"] == *machine.id).unwrap();
    str(&own["certFingerprint"]).to_owned()
}

#[test]
fn two_machines_join_one_group_and_show_each_others_sessions_and_a_removed_and_a_leaving_machine_go() {
    run(life(false, false));
}

#[test]
#[ignore = "needs Node.js and ASB_BASELINE"]
fn a_group_with_a_machine_of_the_baseline_has_the_same_life_in_each_direction() {
    run(async {
        life(false, true).await;
        life(true, false).await;
    });
}

/// `test/phone-gateway.test.mjs` with the real group behind the member routes: one machine, and two certificates that ask it.
struct Asked {
    machine: Port,
    _folder: TempDir,
    port: u16,
}

const JOINER: &str = "member";
const STRANGER: &str = "good";

fn certificate(name: &str) -> String {
    tls::fingerprint(&identity(&[name]).chain[0])
}

fn join_body(code: &str, name: &str) -> Value {
    json!({ "code": code, "name": name, "addresses": [lan("127.0.0.9")], "port": 4999 })
}

impl Asked {
    async fn new() -> Self {
        let folder = short_folder();
        let machine = Port::start(&folder, "debian", &json!([claude(1, json!({ "title": "Shared row" }))])).await;
        for _ in 0..5 {
            let port = free_port().await;
            if machine.listen(port).await {
                machine.group.start().await.unwrap();
                return Self { machine, _folder: folder, port };
            }
        }
        panic!("no free port");
    }

    /// The status and the body of a request with this certificate, or with a phone token.
    async fn ask(
        &self,
        method: &'static str,
        path: &str,
        name: &str,
        token: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let own = (!name.is_empty()).then(|| identity(&[name]));
        let fingerprint = self.machine.gateway.status().await.unwrap().fingerprint;
        let security = Security::Pinned { config: tls::pinned_client(own.as_ref()).unwrap(), fingerprint };
        let target = Target { host: LOOPBACK.into(), port: self.port.into(), security };
        let headers = if token.is_empty() { vec![] } else { vec![("authorization", format!("Bearer {token}"))] };
        let body = body.map(|body| Bytes::from(body.to_string()));
        let limits = Limits { total: Some(Duration::from_secs(10)), ..Limits::default() };
        let mut reply = send(&target, Call { method, path: path.into(), headers, body, limits }).await.unwrap();
        let raw = reply.bytes(usize::MAX).await.unwrap();
        (reply.status, js::parse(&String::from_utf8(raw).unwrap()).unwrap_or_default())
    }

    async fn get(&self, path: &str, name: &str) -> (u16, Value) {
        self.ask("GET", &format!("/peer/{path}"), name, "", None).await
    }

    async fn post(&self, path: &str, name: &str, body: Value) -> (u16, Value) {
        self.ask("POST", &format!("/peer/{path}"), name, "", Some(body)).await
    }

    async fn code(&self) -> String {
        code_of(&self.machine.group.invite().await.unwrap().link)
    }

    async fn phone_hello(&self, token: &str) -> (u16, Value) {
        self.ask("GET", "/phone/v1/hello", "", token, None).await
    }

    async fn status(&self) -> Value {
        status(&self.machine.group).await
    }

    /// The device ID and the token of a new phone.
    async fn pair(&self, name: &str) -> (String, String) {
        let code = code_of(&self.machine.gateway.create_pairing().await.unwrap().uri);
        let body = json!({ "code": code, "deviceName": name });
        let (status, body) = self.ask("POST", "/phone/v1/pair", "", "", Some(body)).await;
        assert_eq!(status, 200, "{body}");
        (str(&body["deviceId"]).into(), str(&body["token"]).into())
    }
}

/// The code of a join link or a pairing link.
fn code_of(link: &str) -> String {
    let link = url::Url::parse(link).unwrap();
    link.query_pairs().find(|(key, _)| key == "c").unwrap().1.into_owned()
}

fn error(status: u16, text: &str) -> (u16, Value) {
    (status, json!({ "error": text }))
}

#[test]
fn peer_routes_need_a_member_certificate_and_join_takes_any_certificate_with_a_valid_code() {
    run(async {
        let machine = Asked::new().await;
        assert_eq!(machine.get("v1/hello", "").await.0, 401);
        assert_eq!(machine.get("v1/hello", JOINER).await.0, 401);
        assert_eq!(machine.post("v1/hello", JOINER, json!({})).await.0, 405);
        let first = machine.code().await;
        let join = async |body: Value, name: &str| machine.post("v1/join", name, body).await;
        assert_eq!(join(join_body(&first, "laptop"), "").await.0, 401);
        assert_eq!(join(with(&join_body(&first, "laptop"), json!({ "extra": 1 })), JOINER).await.0, 400);
        const BAD_CODE: &str = "This join code is not valid. Make a new invite.";
        assert_eq!(join(join_body(&"x".repeat(27), "laptop"), JOINER).await, error(401, BAD_CODE));
        let taken = json!({ "error": "Another machine in the group has this name.", "suggestion": "DEBIAN-2" });
        assert_eq!(join(join_body(&first, "DEBIAN"), JOINER).await, (409, taken));
        let (status, body) = join(join_body(&first, "my laptop"), JOINER).await;
        assert_eq!((status, &body["suggestion"]), (409, &json!("mylaptop")));
        let (status, joined) = join(join_body(&first, "laptop"), JOINER).await;
        assert_eq!(status, 200);
        let own = machine.status().await;
        assert_eq!(joined.as_object().unwrap().keys().collect::<Vec<_>>(), ["groupId", "group"]);
        assert_eq!((&joined["groupId"], joined["group"].get("self")), (&own["groupId"], None));
        let ids = json!([own["self"]["machineId"], certificate(JOINER)[..16]]);
        assert_eq!(
            [members(&joined["group"], "name"), members(&joined["group"], "machineId")],
            [json!(["debian", "laptop"]), ids]
        );
        // One use.
        assert_eq!(join(join_body(&first, "again"), STRANGER).await.0, 401);
        // A member gets the member routes.
        let (status, hello) = machine.get("v1/hello", JOINER).await;
        let shown = ["machineId", "name", "groupId", "api", "asbVersion"].map(|name| hello[name].clone());
        assert_eq!(
            (status, json!(shown)),
            (200, json!([own["self"]["machineId"], "debian", own["groupId"], 1, VERSION]))
        );
        assert_eq!(machine.get("v1/group", JOINER).await, (200, joined["group"].clone()));
        assert_eq!(machine.get("v1/group", STRANGER).await.0, 401);
        // A member that joins again gets the group with its saved name, and the invite is used.
        let repeated = machine.code().await;
        let (status, again) = join(join_body(&repeated, "other"), JOINER).await;
        assert_eq!(
            (status, &again["groupId"], members(&again["group"], "name")),
            (200, &own["groupId"], json!(["debian", "laptop"]))
        );
        assert_eq!(join(join_body(&repeated, "other"), JOINER).await.0, 401);
        // The phone hello lists the members.
        let (_, token) = machine.pair("Pixel").await;
        let engines = machine.phone_hello(&token).await.1["engines"].clone();
        let fingerprint = machine.machine.gateway.credentials().await.unwrap().fingerprint;
        assert_eq!(
            engines,
            json!([
                { "machineId": own["self"]["machineId"], "name": "debian", "port": machine.port, "fingerprint": fingerprint,
                    "addresses": [lan(LOOPBACK)] },
                { "machineId": certificate(JOINER)[..16], "name": "laptop", "port": 4999, "fingerprint": certificate(JOINER),
                    "addresses": [lan("127.0.0.9")] }
            ])
        );
        // A leave adds a tombstone; the machine cannot come back with the same certificate.
        assert_eq!(machine.post("v1/leave", JOINER, json!({ "x": 1 })).await.0, 400);
        assert_eq!(machine.post("v1/leave", JOINER, json!({})).await, (200, json!({ "left": true })));
        assert_eq!(machine.get("v1/hello", JOINER).await.0, 410);
        let removed = error(409, "This machine was removed. Reset its identity and join again.");
        assert_eq!(join(join_body(&machine.code().await, "laptop"), JOINER).await, removed);
        assert_eq!(members(&machine.status().await, "name"), json!(["debian"]));
        // Eight wrong codes void the invite.
        let last = machine.code().await;
        for _ in 0..8 {
            assert_eq!(join(join_body(&"y".repeat(27), "laptop"), STRANGER).await.0, 401);
        }
        assert_eq!(join(join_body(&last, "stranger"), STRANGER).await.0, 401);
        assert_eq!(*machine.machine.logs.borrow(), [""; 0]);
        machine.machine.group.stop().await;
    });
}

#[test]
fn a_group_phone_token_works_on_the_phone_routes_and_pairing_and_revoking_follow_the_group() {
    run(async {
        let machine = Asked::new().await;
        let (before_id, before) = machine.pair("Before").await;
        let names = async || -> Value {
            let status = machine.status().await;
            status["phones"].as_array().unwrap().iter().map(|phone| phone["name"].clone()).collect()
        };
        machine.machine.group.invite().await.unwrap();
        assert_eq!(names().await, json!(["Before"]));
        let token = "a".repeat(43);
        let shared =
            PairedPhone { id: "abcdefabcdef".into(), name: "Shared".into(), token_hash: super::oracle::sha256(&token) };
        machine.machine.group.phone_paired(shared).await;
        let (status, hello) = machine.phone_hello(&token).await;
        assert_eq!((status, &hello["deviceId"]), (200, &json!("abcdefabcdef")));
        let paired = machine.machine.gateway.devices().await.unwrap();
        assert_eq!(paired.iter().map(|device| device.name.to_string_lossy()).collect::<Vec<_>>(), ["Before"]);
        // A phone that is paired while in the group joins the group list; a revoked phone gets a tombstone.
        let (_, after) = machine.pair("After").await;
        assert_eq!(machine.phone_hello(&after).await.0, 200);
        assert_eq!(names().await, json!(["Before", "Shared", "After"]));
        machine.machine.gateway.revoke_device(&before_id).await.unwrap();
        assert_eq!(names().await, json!(["Shared", "After"]));
        assert_eq!(machine.phone_hello(&before).await.0, 401);
        // The members get the entry of the phone only, never a switch or its file.
        let settings = json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": machine.port, "message": false });
        machine.machine.gateway.update_settings(settings.into()).await.unwrap();
        let group = PeerRoutes::group(&machine.machine.group).await.unwrap().to_value();
        let phone = &group["phones"][0];
        assert_eq!(
            phone.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["deviceId", "name", "tokenHash", "addedBy", "addedAtMs"]
        );
        assert!(fs::exists(at(&machine._folder, "config/asb/phone-message.json")).unwrap());
        assert!(!group.to_string().contains("phone-message"));
        assert_eq!(machine.ask("GET", "/peer/v1/group", "", &after, None).await.0, 401);
        machine.machine.group.stop().await;
    });
}
