//! Whole lives of the switchboard against `fixtures/switchboard-server.json`, which `fixtures/make-switchboard-server.mjs` made with Node.js and the
//! baseline. `ASB_SWITCHBOARD_VALUES` names the file of a longer run.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use asb_core::references::parse_reference;
use asb_engine::gateway::{Gateway, GatewayOptions, PeerRoutes as _, ReferenceScopes};
use asb_engine::group::{GroupOptions, MachineGroup, PeerBody, PeerCall};
use asb_engine::relay::{BindRequest, TargetBinder as _, Wake};
use asb_engine::snapshot::Invalidation;
use regex::Regex;
use sha2::{Digest, Sha256};

use super::*;
use crate::part_group::{TestClient, TestGateway, TestTimers, id, pin, reply};

fn str(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("{value}"))
}

fn digest(text: &str) -> String {
    format!("#{}", &Sha256::digest(text).iter().map(|byte| format!("{byte:02x}")).collect::<String>()[..16])
}

/// What is another one in each run, apart from the IDs that the replay knows.
static OTHERS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    let words = [
        ("()[0-9a-f]{64}", "<hash>"),
        (r#"((?:pid|Pid)\\?":|PID )\d+"#, "<pid>"),
        (r#"((?:procStart|ProcStart)\\?":\\?")\d+"#, "<start>"),
        (r#"(remainingMs\\?":)\d+"#, "<ms>"),
        // The made-up ones begin with eight zeros.
        (r#"(msgId\\?":\\?")(?:[1-9a-f]|0[1-9a-f]|00[1-9a-f]|000[1-9a-f]|0{4}[1-9a-f])[0-9a-f-]+"#, "<random>"),
    ];
    words.map(|(pattern, word)| (Regex::new(pattern).unwrap(), word)).into()
});

/// The made-up member: its replies, and the tag of its list.
struct Member {
    is_up: Cell<bool>,
    tag: Cell<u32>,
    body: RefCell<Value>,
    reply: RefCell<Value>,
}

struct Life {
    home: Home,
    clock: TestClock,
    board: Switchboard,
    client: Client,
    relay: Rc<TestRelay>,
    group: Option<MachineGroup>,
    gateway: Rc<TestGateway>,
    member: Rc<Member>,
    member_client: Rc<TestClient>,
    timers: Rc<TestTimers>,
    logs: Rc<RefCell<Vec<String>>>,
    sounds: Rc<RefCell<Vec<Value>>>,
    switches: Rc<RefCell<Value>>,
    rows: Value,
    revision: String,
    tags: BTreeMap<String, String>,
    requests: Vec<String>,
    last: HashMap<&'static str, String>,
    stream: TcpStream,
    store: RequestStore,
    marks: u32,
}

pub(super) fn phones(home: &Home, seen_at_ms: &Value, is_paired: bool) {
    let device = json!({ "id": "a1b2c3d4e5f6", "name": "Pixel", "tokenSha256": "c".repeat(64), "createdAtMs": 1, "lastSeenAtMs": seen_at_ms });
    let devices = if is_paired { vec![device] } else { vec![] };
    let settings = json!({ "schema": 2, "enabled": false, "bindAddresses": [], "port": 4630, "devices": devices });
    home.put("<home>/.config/asb/phone.json", &settings.to_string(), NOW, 0o600);
}

impl Life {
    async fn start(life: &Value) -> Self {
        let (home, clock, logs) = (Home::new(), TestClock::new(), Rc::<RefCell<Vec<String>>>::default());
        for step in life["setup"].as_array().unwrap() {
            change_file(&home, step);
        }
        let mut options = options_in(&home, &clock, &logs);
        let relay = TestRelay::new(&home);
        let switches =
            Rc::new(RefCell::new(json!({ "answer": false, "approve": false, "message": false, "sendText": false,
            "running": true, "paired": true, "seenAtMs": NOW })));
        let gateway = Rc::new(TestGateway::new("a", "10.0.0.1"));
        let (timers, member_client) = (TestTimers::new(&clock.0), Rc::<TestClient>::default());
        let member = Rc::new(Member {
            is_up: Cell::new(true),
            tag: Cell::default(),
            body: RefCell::new(js::parse(str(&life["member"])).unwrap()),
            reply: RefCell::new(json!({ "status": 200, "body": { "sent": true, "answered": true } })),
        });
        let late: Rc<RefCell<Option<Switchboard>>> = Rc::default();
        let group = (life["hasGroup"] == true).then(|| {
            let (lines, changed) = (logs.clone(), late.clone());
            let group = MachineGroup::new(GroupOptions {
                now: clock.clock(),
                log: Box::new(move |line| lines.borrow_mut().push(line.to_owned())),
                on_change: Box::new(move || {
                    if let Some(board) = &*changed.borrow() {
                        board.server().invalidate_dashboard("peer-sessions", Invalidation::SOFT);
                    }
                }),
                client: member_client.clone(),
                timers: timers.clone(),
                ..GroupOptions::new(&home.at("group.json"), options.asb.clone(), "desk")
            });
            group.set_gateway(gateway.clone());
            group
        });
        let (answers, file) = (member.clone(), home.at("group.json"));
        member_client.answers(move |call| {
            let name = call.path.split('?').next().unwrap();
            let is = |route: &str| name == route;
            if !answers.is_up.get() {
                return None;
            }
            Some(if is("/peer/v1/hello") {
                reply(200, json!({ "api": 1, "machineId": id("b"), "asbVersion": "1.26.0" }))
            } else if is("/peer/v1/group") {
                let mut group: Value = js::parse(&fs::read_to_string(&file).unwrap()).unwrap();
                group.as_object_mut().unwrap().shift_remove("self");
                reply(200, group)
            } else if is("/peer/v1/sessions") {
                let etag = format!("t{}", answers.tag.get());
                let is_same = call.etag == etag;
                let body = if is_same { Value::Null } else { answers.body.borrow().clone() };
                asb_engine::http::ClientReply { etag, ..reply(if is_same { 304 } else { 200 }, body) }
            } else if is("/peer/v2/board") || is("/peer/v1/activity") {
                reply(404, json!({ "error": "Route is not available." }))
            } else {
                let answer = answers.reply.borrow();
                reply(answer["status"].as_u64().unwrap() as u16, answer["body"].clone())
            })
        });
        phones(&home, &NOW.into(), true);
        let (env, folder) = (options.env.clone(), home.path().to_owned());
        let sounds: Rc<RefCell<Vec<Value>>> = Rc::default();
        let played = sounds.clone();
        let on = |name: &'static str| -> Rc<dyn Fn() -> bool> {
            let switches = switches.clone();
            Rc::new(move || switches.borrow()[name] == true)
        };
        options.claude.local.use_question_text(true);
        options.wake_wait = Duration::from_secs(8);
        options.usage_ledger_file = home.at("usage/ledger.json");
        options.play_sound = Some(Rc::new(move |sound| played.borrow_mut().push(sound.file().into())));
        options.machine =
            Rc::new(|| asb_core::activity::messages::Machine { machine_id: id("a"), name: "desk".into() });
        options.reference_scopes = Rc::new(|| ReferenceScopes::new(b"made-up secret"));
        options.relay = Some(relay.clone());
        options.group = group.clone();
        options.devices = Rc::new(move || {
            // A new one reads the file of the last step.
            let phone = Gateway::new(GatewayOptions::new(9, "1.26.0", "desk", env.clone(), &folder)).unwrap();
            Box::pin(async move { phone.devices().await })
        });
        options.answer_ready = on("answer");
        options.approve_ready = on("approve");
        options.message_ready = on("message");
        options.send_text_ready = on("sendText");
        let store = options.requests.clone();
        let board = Switchboard::new(options);
        late.replace(Some(board.clone()));
        if let Some(group) = &group {
            group.set_server(Rc::new(board.clone()));
        }
        let client = Client::of(&board).await;
        let stream = client.stream("/api/events?ui=11111111-1111-4111-8111-111111111111").await;
        let mut life = Self {
            home,
            clock,
            board,
            client,
            relay,
            group,
            gateway,
            member,
            member_client,
            timers,
            logs,
            sounds,
            switches,
            rows: json!([]),
            revision: String::new(),
            tags: BTreeMap::new(),
            requests: Vec::new(),
            last: HashMap::new(),
            stream,
            store,
            marks: 0,
        };
        if let Some(group) = &life.group {
            group.start().await.unwrap();
            life.idle().await;
        }
        life.events().await;
        life
    }

    /// The events of the window, up to the mark of the step.
    async fn events(&mut self) -> String {
        self.marks += 1;
        self.board.server().snapshot().broadcast("mark", &self.marks.into());
        let mark = format!("event: mark\ndata: {}\n\n", self.marks);
        let (mut text, mut buffer) = (String::new(), [0; 4096]);
        while !text.contains(&mark) {
            let count = self.stream.read(&mut buffer).await.unwrap();
            assert!(count > 0, "the stream ended");
            text.push_str(std::str::from_utf8(&buffer[..count]).unwrap());
        }
        // Without the head and the sizes of the chunks.
        let text =
            text.split_once("\r\n\r\n").filter(|(head, _)| head.starts_with("HTTP")).map_or(&*text, |(_, rest)| rest);
        let lines =
            text.split("\r\n").filter(|part| !part.is_empty() && !part.chars().all(|digit| digit.is_ascii_hexdigit()));
        let text = lines.collect::<String>().replace(&mark, "");
        // The time of these two depends on the speed of the PC.
        let is_kept = |event: &&str| {
            !event.is_empty()
                && !["status-check", "file-change", "connector-inbox"]
                    .iter()
                    .any(|reason| event.contains(&format!("\"reason\":\"{reason}\"")))
        };
        text.split("\n\n").filter(is_kept).collect::<Vec<_>>().join("\n\n")
    }

    /// Each poller waits with three timers.
    async fn idle(&self) {
        let count = 3 * self.group.as_ref().unwrap().pollers().len();
        until("the end of the polls", || self.timers.delays().len() == count).await;
    }

    /// The text without what is another one in each run.
    fn plain(&self, text: &str) -> String {
        let mut text = text.replace(self.home.path(), "<home>");
        for (tag, word) in &self.tags {
            text = text.replace(tag, word);
        }
        for row in self.rows.as_array().unwrap() {
            if let Some(compact) = row["compactReference"].as_str() {
                text = text.replace(compact, &format!("<compact {}>", str(&row["id"])));
            }
        }
        for (index, id) in self.requests.iter().enumerate() {
            text = text.replace(id, &format!("<request {index}>"));
        }
        for (pattern, word) in &*OTHERS {
            text = pattern.replace_all(&text, format!("${{1}}{word}")).into_owned();
        }
        text
    }

    /// The text of a step with the references and the request IDs of this run.
    fn known(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for row in self.rows.as_array().unwrap() {
            for (word, key) in [("ref", "reference"), ("compact", "compactReference")] {
                let place = format!("<{word} {}>", str(&row["id"]));
                text = text.replace(&place, row[key].as_str().unwrap_or("asb:v1:none"));
            }
        }
        for (index, id) in self.requests.iter().enumerate() {
            text = text.replace(&format!("<request {index}>"), id);
        }
        // A row or a request that does not exist now.
        while let Some(start) = ["<ref ", "<compact ", "<request "].iter().find_map(|start| text.find(start)) {
            let end = start + text[start..].find('>').unwrap();
            let word = if text[start..].starts_with("<request") { "0".repeat(32) } else { "asb:v1:none".to_owned() };
            text.replace_range(start..=end, &word);
        }
        self.home.real(&text)
    }

    async fn request(&mut self, step: &Value) -> Value {
        let headers = step["headers"].as_array().into_iter().flatten();
        let headers: Vec<(&str, String)> =
            headers.map(|pair| (str(&pair[0]), str(&pair[1]).replace("<revision>", &self.revision))).collect();
        let headers: Vec<(&str, &str)> = headers.iter().map(|(name, value)| (*name, &**value)).collect();
        let body = step["body"].as_str().map(|body| self.known(body));
        let path = &*self.known(str(&step["path"]));
        let answer = self.client.send(str(&step["method"]), path, &headers, body.as_deref()).await;
        if path == "/api/agent/wait"
            && answer.status == 200
            && let Some(id) = answer.json()["requestId"].as_str()
            && !self.requests.iter().any(|known| known == id)
        {
            self.requests.push(id.to_owned());
        }
        json!([answer.status, answer.body])
    }

    async fn perform(&mut self, step: &Value) -> Value {
        let peer = |reply: Result<PeerReply, asb_engine::HttpError>| match reply {
            Ok(reply) => json!({ "status": reply.status, "body": reply.body.to_value() }),
            Err(error) => json!({ "error": error.message }),
        };
        match str(&step["do"]) {
            "clock" => self.clock.add(step["ms"].as_i64().unwrap()),
            "switch" => {
                self.switches.borrow_mut().as_object_mut().unwrap().extend(step["change"].as_object().unwrap().clone());
                let switches = self.switches.borrow().clone();
                self.gateway.can_answer.set(switches["answer"] == true);
                self.gateway.can_approve.set(switches["approve"] == true);
                self.gateway.can_message.set(switches["message"] == true);
                self.gateway.can_send_text.set(switches["sendText"] == true);
                self.relay.is_running.set(switches["running"] == true);
                phones(&self.home, &switches["seenAtMs"], switches["paired"] == true);
            }
            "replies" => {
                let outcome = |value: &Value| asb_engine::relay::checks::bound_reply(&value.clone().into()).unwrap();
                let change = step["change"].as_object().unwrap();
                for (name, value) in change {
                    match name.as_str() {
                        "openOnDemand" => self.relay.opens_on_demand.set(value == true),
                        "deliver" => self.relay.delivered.set(outcome(value)),
                        "sendExact" => self.relay.sent.set(outcome(value)),
                        other => panic!("{other}"),
                    }
                }
            }
            "record" => {
                let holder = step["holder"].as_u64().unwrap() as usize;
                self.home.record(holder, str(&step["folder"]), &step["fields"], self.clock.now());
            }
            "request" => return self.request(step).await,
            "member" => {
                if let Some(mode) = step["mode"].as_str() {
                    self.member.is_up.set(mode == "up");
                }
                if !step["reply"].is_null() {
                    self.member.reply.replace(step["reply"].clone());
                }
                if let Some(body) = step["body"].as_str() {
                    self.member.body.replace(js::parse(body).unwrap());
                    self.member.tag.set(self.member.tag.get() + 1);
                }
            }
            "poll" => {
                if self.group.is_some() {
                    self.idle().await;
                    let delays = self.timers.delays();
                    self.timers.fire_all(&delays).await;
                    self.idle().await;
                }
            }
            "bind" => {
                let request = &step["request"];
                let wake = request["wakeWithinMs"].as_i64().map_or(Wake::IfPossible, Wake::WithinMs);
                let bound = self.board.bind(BindRequest {
                    reference: self.known(str(&request["reference"])),
                    message_id: str(&request["msgId"]).to_owned(),
                    remaining_ms: request["remainingMs"].as_i64().unwrap(),
                    wake,
                });
                return match bound.await {
                    Ok(binding) if binding == Binding::default() => "ready".into(),
                    Ok(binding) => json!(binding),
                    Err(code) => json!({ "code": code }),
                };
            }
            "push" => {
                let group = self.group.as_ref().unwrap();
                return peer(group.board(Some(step["value"].clone().into()), pin("b")).await);
            }
            "pull" => {
                let group = self.group.as_ref().unwrap();
                return peer(group.board_pull(step["sinceMs"].as_i64().unwrap(), pin("b")).await);
            }
            "peerMessage" => {
                let group = self.group.as_ref().unwrap();
                return peer(group.message(Some(step["value"].clone().into()), pin("b")).await);
            }
            "peerAnswer" => {
                let value = js::parse(&self.known(&js::stringify(&step["value"]))).unwrap();
                return peer(self.group.as_ref().unwrap().answer(value.into()).await);
            }
            _ => change_file(&self.home, step),
        }
        Value::Null
    }

    /// The step, and then what everybody can see: the same names and texts as in the maker.
    async fn step(&mut self, step: &Value) -> Result<(), String> {
        let reply = js::stringify(&self.perform(step).await);
        let wanted = &step["wanted"];
        if let Some(lines) = wanted["programs"].as_str() {
            let count = js::parse(lines).unwrap().as_array().unwrap().len();
            let home = &self.home;
            // A program writes its line some time after its start.
            for _ in 0..400 {
                if home.read("programs.log").lines().count() >= count {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        // A timer of the engine does it too, at another time in each run.
        self.store.sweep();
        let list = self.client.get("/api/dashboard?force=1").await.body;
        let parsed = js::parse(&list).unwrap();
        self.rows = parsed["threads"].clone();
        self.revision = str(&parsed["sourcesRevision"]).to_owned();
        for row in self.rows.as_array().unwrap() {
            if let (Some(tag), true) = (row["referenceScope"].as_str(), row["remote"] != true) {
                self.tags.insert(tag.to_owned(), format!("<tag {}>", str(&row["sourceId"])));
            }
            // A row that shares its log has a reference only.
            if let Some(Ok(reference)) = row["reference"].as_str().map(parse_reference)
                && row["remote"] != true
            {
                let word = format!("<tag {}>", str(&row["sourceId"]));
                self.tags.insert(reference.scope_tag().to_owned(), word);
            }
        }
        let phone = [("x-asb-phone-device-id", "a1b2c3d4e5f6"), ("x-asb-phone-device-name", "Pixel")];
        let member = match &self.group {
            Some(group) => {
                let reply = group.sessions(None).await.unwrap();
                json!([reply.status, reply.body])
            }
            None => Value::Null,
        };
        let is_kept = |call: &&PeerCall| {
            let polls =
                ["/peer/v1/hello", "/peer/v1/sessions", "/peer/v1/group", "/peer/v1/activity", "/peer/v2/board?"];
            !polls.iter().any(|start| call.path.starts_with(start))
        };
        let calls = self.member_client.calls.take();
        let sent: Vec<Value> = calls.iter().filter(is_kept).map(call_of).collect();
        let programs = self.home.read("programs.log");
        let state = |name: &str| self.home.read(&format!(".local/state/asb/{name}"));
        let seen = [
            ("reply", reply),
            ("board", list),
            ("phone", self.client.send("GET", "/api/dashboard?text=1", &phone, None).await.body),
            ("panel", self.client.get("/api/panel").await.body),
            ("member", js::stringify(&member)),
            ("pending", state("pending.json")),
            ("sync", state("board-sync.json")),
            ("relay", js::stringify(&self.relay.calls.take().into())),
            ("sent", js::stringify(&sent.into())),
            ("sounds", js::stringify(&self.sounds.take().into())),
            ("logs", js::stringify(&json!(self.logs.take()))),
            ("programs", js::stringify(&programs.lines().collect::<Vec<_>>().into())),
            ("events", self.events().await),
        ];
        let mut faults = Vec::new();
        for (name, text) in seen {
            let text = self.plain(&text);
            let before = self.last.insert(name, text.clone());
            match wanted[name].as_str() {
                Some(wanted) if wanted.starts_with('#') => {
                    if digest(&text) != wanted {
                        faults.push(format!("{name}: another text: {}", text.chars().take(3000).collect::<String>()));
                    }
                }
                Some(wanted) if text != wanted => faults.push(format!("{name}: {}", difference(wanted, &text))),
                None if before.as_ref() != Some(&text) => {
                    faults.push(format!("{name} changed: {}", difference(&before.unwrap_or_default(), &text)));
                }
                _ => {}
            }
        }
        if faults.is_empty() { Ok(()) } else { Err(faults.join("\n  ")) }
    }
}

fn call_of(call: &PeerCall) -> Value {
    let body = call.body.as_ref().map(|body| match body {
        PeerBody::Json(body) => body.to_value(),
        PeerBody::File(_) => panic!("no life has a file"),
    });
    json!([call.method, call.path, body])
}

/// The place where the texts begin to differ.
fn difference(wanted: &str, got: &str) -> String {
    let same = wanted.bytes().zip(got.bytes()).take_while(|(one, other)| one == other).count();
    let part = |text: &str| {
        String::from_utf8_lossy(&text.as_bytes()[same.saturating_sub(160)..(same + 160).min(text.len())]).into_owned()
    };
    format!("\n    wanted {}\n    got    {}", part(wanted), part(got))
}

fn change_file(home: &Home, step: &Value) {
    let (name, text) = (str(&step["name"]), step["text"].as_str().unwrap_or_default());
    let mode = || step["mode"].as_u64().unwrap() as u32;
    let at_ms = || step["atMs"].as_f64().unwrap() as i64;
    match str(&step["do"]) {
        "put" => home.put(name, text, at_ms(), mode()),
        "append" => home.append(name, text, at_ms()),
        "folder" => home.folder(name, mode()),
        "sql" => home.sql(name, text),
        "remove" => home.remove(name),
        other => panic!("{other}"),
    }
}

/// The first step of the life that differs.
fn play(number: usize, life: &Value) -> Result<(), String> {
    run(async {
        let mut state = Life::start(life).await;
        let mut result = Ok(());
        for (index, step) in life["steps"].as_array().unwrap().iter().enumerate() {
            if let Err(fault) = state.step(step).await {
                let mut step = step.clone();
                step.as_object_mut().unwrap().shift_remove("wanted");
                result = Err(format!("life {number}, step {index} {step}\n  {fault}"));
                break;
            }
        }
        state.board.wake().close();
        state.board.close().await;
        if let Some(group) = &state.group {
            group.stop().await;
        }
        result
    })
}

#[test]
fn whole_lives_are_the_ones_of_the_baseline() {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/switchboard-server.json");
    let file = std::env::var("ASB_SWITCHBOARD_VALUES").unwrap_or_else(|_| default.into());
    let lives = js::parse(&fs::read_to_string(file).unwrap()).unwrap();
    let lives = lives.as_array().unwrap();
    assert!(!lives.is_empty());
    let mut faults = Vec::new();
    for (number, life) in lives.iter().enumerate() {
        let Err(first) = play(number, life) else { continue };
        println!("the first play: {first}");
        // The clock of a life is made up, but the timers of the engine are real: on a busy PC a status check can come between a step of the clock and
        // its scan, also in 1.26.0. So only a life that differs two times is a fault.
        if let Err(second) = play(number, life) {
            faults.push(format!("the first play: {first}\nthe second play: {second}"));
        }
    }
    assert!(faults.is_empty(), "{} of {} lives differ\n{}", faults.len(), lives.len(), faults.join("\n"));
}
