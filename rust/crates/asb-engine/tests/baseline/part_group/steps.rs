//! Whole lives of a machine group against `fixtures/machine-group-steps.json`: the same steps give the same replies, files, log lines, requests, and state
//! as the baseline.

use std::collections::BTreeMap;

use asb_core::js::Units;
use asb_core::machine_group::{object, text};
use asb_core::phone_files::ClaimedFile;
use asb_core::usage::buckets::Period;
use asb_engine::board_sync::{BoardReply, SyncGroup as _};
use asb_engine::gateway::{ChatRequest, PeerReply, PeerRoutes, TextReply};

use super::oracle::{board_of, difference, field, is_true, list, number, string, values};
use super::version::{UpdateState, UpdateStatus};
use super::*;

/// What the group did since the last step.
#[derive(Default)]
struct Seen {
    calls: Vec<String>,
    polls: Vec<String>,
    logs: Vec<String>,
    acts: Vec<String>,
    changes: u32,
}

/// The made-up world of one life.
struct Life {
    folder: TempDir,
    clock: Arc<AtomicI64>,
    timers: Rc<TestTimers>,
    /// `net`, `gateway`, `server`, `updater`, and `board` of the generator.
    world: RefCell<BTreeMap<String, Lossless>>,
    seen: RefCell<Seen>,
    machine: RefCell<Option<MachineGroup>>,
    has_scan: Cell<bool>,
    file_count: Cell<usize>,
    /// The answers come one after the other.
    answers: tokio::sync::Mutex<()>,
    network_turn: tokio::sync::Mutex<()>,
    open_requests: Cell<usize>,
    older: RefCell<Option<Lossless>>,
}

fn array(items: impl IntoIterator<Item = Lossless>) -> Lossless {
    Lossless::Array(items.into_iter().collect())
}

fn flag(value: bool) -> Lossless {
    Lossless::Bool(value)
}

fn count(value: impl Into<f64>) -> Lossless {
    Lossless::Number(value.into())
}

fn or_null(value: Option<Lossless>) -> Lossless {
    value.unwrap_or(Lossless::Null)
}

/// `{ ...base, ...change }`
fn patched(base: &Lossless, change: &Lossless) -> Lossless {
    let (mut base, Lossless::Object(change)) = (base.clone(), change.clone()) else { panic!("no object") };
    match &mut base {
        Lossless::Object(fields) => fields.extend(change),
        _ => base = Lossless::Object(change),
    }
    base
}

fn letter_of(fingerprint: &str) -> &str {
    &fingerprint[..1]
}

impl Life {
    fn part(&self, name: &str) -> Lossless {
        self.world.borrow().get(name).cloned().unwrap_or(Lossless::Null)
    }

    /// A value of the made-up gateway, server, or updater.
    fn value(&self, part: &str, name: &str) -> Lossless {
        field(&self.part(part), name).clone()
    }

    fn is_on(&self, part: &str, name: &str) -> bool {
        is_true(&self.value(part, name))
    }

    fn file(&self, name: &str) -> String {
        at(&self.folder, name)
    }

    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.file(name)).ok()
    }

    fn now(&self) -> i64 {
        self.clock.load(Ordering::Relaxed)
    }

    fn act(&self, name: &str, values: impl IntoIterator<Item = Lossless>) -> PeerReply {
        self.seen.borrow_mut().acts.push(format!("{name} {}", json_text(&array(values))));
        PeerReply { status: 200, body: object([(name, flag(true))]) }
    }

    fn note(&self, line: String) {
        self.seen.borrow_mut().acts.push(line);
    }

    /// The board of the world, with the rows of the members.
    fn scan(&self) -> Board {
        self.has_scan.set(true);
        let value = self.part("board");
        let mut board = board_of(&value);
        for (row, fields) in board.threads.iter_mut().zip(list(field(&value, "threads"))) {
            // The made-up store of open requests: `open_requests` gives them back.
            row.hidden.member_requests =
                fields.get("@requests").map(|requests| list(requests).to_vec()).unwrap_or_default();
        }
        let machine = self.machine.borrow().clone().unwrap();
        machine.merge(&mut board);
        board
    }

    fn mode(&self, fingerprint: &str) -> Option<String> {
        self.value("net", letter_of(fingerprint)).get("mode").map(string)
    }

    fn answer(&self, call: &PeerCall) -> Result<ClientReply, ClientError> {
        let net = self.value("net", letter_of(&call.fingerprint));
        let base = call.path.split('?').next().unwrap().rsplit('/').next().unwrap();
        let address = call.addresses.first().map(|item| item.address.clone()).unwrap_or_default();
        let error =
            |code: &str, message: &str| ClientError { code: code.into(), message: message.into(), handed_off: false };
        let reply = |status: u16, etag: &str, body: Lossless| {
            Ok(ClientReply { status, etag: etag.to_owned(), body, address: address.clone() })
        };
        match self.mode(&call.fingerprint).as_deref() {
            None | Some("down") => return Err(error("ECONNREFUSED", "down")),
            Some("plain") => return Err(error("", "socket hang up")),
            Some("gone") => return reply(410, "", json!({ "error": "removed" }).into()),
            Some("odd") => return reply(500, "", Lossless::Null),
            _ => {}
        }
        match base {
            "hello" => reply(200, "", field(&net, "hello").clone()),
            "sessions" => {
                let tag = string(field(&net, "tag"));
                if call.etag == tag {
                    return reply(304, &tag, Lossless::Null);
                }
                reply(200, &tag, js::parse_lossless(&string(field(&net, "sessions"))).unwrap())
            }
            "group" => {
                let group = js::parse_lossless(&self.read("group.json").unwrap_or_else(|| "{}".into())).unwrap();
                let (Lossless::Object(mut group), Lossless::Object(change)) = (group, field(&net, "group")) else {
                    panic!("no group");
                };
                group.shift_remove(&Units::from("self"));
                for (key, items) in change {
                    let own = group.entry(key.clone()).or_insert_with(|| array([]));
                    let Lossless::Array(own) = own else { panic!("no list") };
                    own.extend(list(items).to_vec());
                }
                reply(200, "", Lossless::Object(group))
            }
            _ => {
                let mut next = field(&net, base).clone();
                if base == "files" {
                    let files = list(&next);
                    let index = self.file_count.replace(self.file_count.get() + 1) % files.len();
                    next = files[index].clone();
                }
                match next {
                    Lossless::Object(_) => {
                        reply(number(field(&next, "status")) as u16, "", field(&next, "body").clone())
                    }
                    _ => Err(error("timeout", "late")),
                }
            }
        }
    }
}

/// The made-up network, gateway, server, and updater of a life.
#[derive(Clone)]
struct Parts(Rc<Life>);

impl MemberClient for Parts {
    fn request(&self, call: PeerCall) -> Sent {
        let body = match &call.body {
            None => String::new(),
            Some(PeerBody::Json(value)) => json_text(value),
            Some(PeerBody::File(data)) => format!("bytes {}", String::from_utf8_lossy(data)),
        };
        let addresses = array(call.addresses.iter().map(|item| array([text(&item.kind), text(&item.address)])));
        let headers = object(call.headers.iter().map(|(name, value)| (*name, text(value))));
        let line = [
            call.method,
            letter_of(&call.fingerprint),
            &call.path,
            &body,
            &json_text(&addresses),
            &call.port.to_string(),
            &json_text(&headers),
            &call.etag,
            letter_of(&call.tls.fingerprint),
            &call.timeout.as_secs_f64().ceil().to_string(),
            &call.last_address,
            &call.max_bytes.to_string(),
        ]
        .join(" | ");
        let is_poll = ["hello", "sessions", "group", "activity"]
            .into_iter()
            .any(|name| call.path.starts_with(&format!("/peer/v1/{name}")));
        {
            let mut seen = self.0.seen.borrow_mut();
            if is_poll { seen.polls.push(line) } else { seen.calls.push(line) }
        }
        let life = self.0.clone();
        Box::pin(async move {
            // A held hello stays open until a later step lets it go.
            let is_held = || is_true(&or_null(life.value("net", letter_of(&call.fingerprint)).get("hold").cloned()));
            let mut turns = 0;
            while call.path.starts_with("/peer/v1/hello") && is_held() {
                turns += 1;
                assert!(turns < 1_000_000, "no step lets the hello go");
                tokio::task::yield_now().await;
            }
            // A real answer comes later than the requests that start at the same time, and the tasks after one answer run before the next.
            // The answer that ends the group comes last: the delete of the file takes real time.
            let ends_group = life.mode(&call.fingerprint).as_deref() == Some("gone");
            if ends_group {
                for turn in 0..10_000 {
                    if turn > 20 && life.open_requests.get() == 0 {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            } else {
                life.open_requests.update(|count| count + 1);
            }
            let _turn = life.answers.lock().await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            if !ends_group {
                life.open_requests.update(|count| count - 1);
            }
            life.answer(&call)
        })
    }

    fn close(&self, _: &str) {}
}

impl GroupGateway for Parts {
    fn network(&self) -> LocalFuture<Result<Network, HttpError>> {
        let life = self.0.clone();
        // The status of a real gateway waits in its queue, which has its own tasks, so the first list request goes out before the first hello.
        let status = tokio::task::spawn_local(async move {
            let _turn = life.network_turn.lock().await;
            tokio::task::yield_now().await;
            Network {
                is_running: life.is_on("gateway", "running"),
                listening: addresses_of(&life.value("gateway", "listening").to_value()),
                port: number(&life.value("gateway", "port")) as u16,
            }
        });
        Box::pin(async { Ok(status.await.unwrap()) })
    }

    fn credentials(&self) -> LocalFuture<Result<GroupTls, HttpError>> {
        ready(Ok(GroupTls { fingerprint: pin("a"), client: Err("no key".into()) }))
    }

    fn identity(&self) -> LocalFuture<String> {
        ready(if self.0.is_on("gateway", "identity") { id("a") } else { String::new() })
    }

    fn devices(&self) -> LocalFuture<Result<Vec<PairedPhone>, HttpError>> {
        ready(Ok(list(&self.0.value("gateway", "devices")).iter().map(phone_of).collect()))
    }

    fn refresh_peer_listener(&self) -> LocalFuture<Result<(), HttpError>> {
        self.0.note("refresh".into());
        ready(Ok(()))
    }

    fn answer_ready(&self) -> bool {
        self.0.is_on("gateway", "answer")
    }

    fn approve_ready(&self) -> bool {
        self.0.is_on("gateway", "approve")
    }

    fn send_text_ready(&self) -> bool {
        self.0.is_on("gateway", "sendText")
    }

    fn message_ready(&self) -> bool {
        self.0.is_on("gateway", "message")
    }

    fn files_ready(&self) -> bool {
        self.0.is_on("gateway", "files")
    }
}

fn phone_of(device: &Lossless) -> PairedPhone {
    let Lossless::String(name) = field(device, "name").clone() else { panic!("no name") };
    PairedPhone { id: string(field(device, "id")), name, token_hash: string(field(device, "tokenSha256")) }
}

fn device_of(device: &Lossless) -> PeerDevice {
    let Lossless::String(name) = field(device, "name").clone() else { panic!("no name") };
    PeerDevice { id: string(field(device, "id")), name }
}

impl GroupServer for Parts {
    fn dashboard(&self, force: bool) -> LocalFuture<Result<(), HttpError>> {
        if force || !self.0.has_scan.get() {
            self.0.scan();
        }
        ready(Ok(()))
    }

    fn phone_approval_recently_seen(&self) -> LocalFuture<bool> {
        ready(self.0.is_on("server", "recent"))
    }

    fn has_open_phone_requests(&self) -> bool {
        self.0.is_on("server", "open")
    }

    fn has_running_wake(&self) -> bool {
        self.0.is_on("server", "wake")
    }

    fn open_requests(&self, row: &Row) -> Vec<Lossless> {
        row.hidden.member_requests.clone()
    }

    fn answer_local_thread(&self, thread_id: &str, answer: Lossless, device: Option<PeerDevice>) -> Option<Reply> {
        let device = or_null(device.map(|device| device.to_json()));
        self.0.is_on("server", "answer").then(|| ready(Ok(self.0.act("answer", [text(thread_id), answer, device]))))
    }

    fn chat_member(&self, chat: MemberChat) -> Option<Reply> {
        self.0.is_on("server", "chat").then(|| {
            let before = or_null(chat.before.as_deref().map(text));
            let limit = or_null(chat.limit.map(count));
            let mut reply = self.0.act("chat", [text(&chat.thread_id), flag(chat.tools), before, limit]);
            if let (Lossless::Object(body), Some(older)) = (&mut reply.body, self.0.older.borrow().clone()) {
                body.insert("older".into(), older);
            }
            ready(Ok(reply))
        })
    }

    fn message_member(&self, message: MemberMessage) -> Option<Reply> {
        self.0.is_on("server", "message").then(|| {
            let values = [
                text(&message.thread_id),
                or_null(message.message_id),
                or_null(message.text),
                or_null(message.files),
                message.device.to_json(),
                or_null(message.file_device_id.as_deref().map(text)),
                flag(message.is_from_board),
            ];
            ready(Ok(self.0.act("message", values)))
        })
    }

    fn activity_member(&self, period: Period) -> LocalFuture<Result<Option<String>, HttpError>> {
        let body = json!({ "period": period.name(), "messages": [] }).to_string();
        ready(Ok(self.0.is_on("server", "activity").then_some(body)))
    }

    fn board_pull(&self, machine_id: &str) -> LocalFuture<()> {
        if self.0.is_on("server", "board") {
            self.0.seen.borrow_mut().polls.push(format!("pull {machine_id}"));
        }
        ready(())
    }

    fn board_resume(&self) -> LocalFuture<()> {
        if self.0.is_on("server", "board") {
            self.0.note("resume".into());
        }
        ready(())
    }

    fn board_peer_push(&self, value: Lossless, caller_id: &str) -> Option<LocalFuture<BoardReply>> {
        self.0.is_on("server", "board").then(|| {
            let PeerReply { status, body } = self.0.act("push", [value, text(caller_id)]);
            ready(BoardReply { status, body })
        })
    }

    fn board_peer_pull(&self, since_ms: i64) -> Option<LocalFuture<BoardReply>> {
        self.0.is_on("server", "board").then(|| {
            let PeerReply { status, body } = self.0.act("pull", [count(since_ms as f64)]);
            ready(BoardReply { status, body })
        })
    }
}

impl GroupUpdater for Parts {
    fn refusal(&self) -> String {
        string(&self.0.value("updater", "refusal"))
    }

    fn state(&self) -> LocalFuture<UpdateStatus> {
        let status = self.0.value("updater", "state");
        let state = match &*string(field(&status, "state")) {
            "running" => UpdateState::Running,
            "failed" => UpdateState::Failed,
            _ => UpdateState::Idle,
        };
        let Lossless::String(error) = field(&status, "error").clone() else { panic!("no error text") };
        ready(UpdateStatus { state, error })
    }

    fn start(&self, fetch_package: FetchPackage) -> LocalFuture<Result<(), GroupError>> {
        let life = self.0.clone();
        Box::pin(async move {
            life.note("start".into());
            if life.is_on("updater", "busy") {
                return Err(HttpError::new(409, "An update runs already.").into());
            }
            let package = fetch_package.await?;
            life.note(format!("package {}", json_text(&package)));
            Ok(())
        })
    }

    fn tried(&self, build: &str) -> LocalFuture<bool> {
        ready(list(&self.0.value("updater", "tried")).contains(&text(build)))
    }

    fn mark_tried(&self, build: &str) -> LocalFuture<Result<(), HttpError>> {
        if self.0.is_on("updater", "stuck") {
            return ready(Err(HttpError::new(500, "no disk")));
        }
        self.0.note(format!("mark {build}"));
        let mut tried = list(&self.0.value("updater", "tried")).to_vec();
        tried.push(text(build));
        let next = patched(&self.0.part("updater"), &object([("tried", Lossless::Array(tried))]));
        self.0.world.borrow_mut().insert("updater".into(), next);
        ready(Ok(()))
    }

    fn package(&self, _: Vec<(String, String)>) -> LocalFuture<Result<TextReply, HttpError>> {
        ready(Ok(TextReply { status: 200, etag: String::new(), body: r#"{"own":1}"#.into() }))
    }
}

/// The reply of a step: its value, or an error whose status is 500 for an error with none.
type Outcome = Result<Lossless, GroupError>;

fn peer_reply(reply: Result<PeerReply, HttpError>) -> Outcome {
    let reply = reply?;
    Ok(object([("status", count(reply.status)), ("body", reply.body)]))
}

fn text_reply(reply: Result<TextReply, HttpError>) -> Outcome {
    let reply = reply?;
    Ok(object([("status", count(reply.status)), ("body", js::parse_lossless(&reply.body).unwrap())]))
}

fn own_json(machine_id: &str, name: &str) -> Lossless {
    object([("machineId", text(machine_id)), ("name", text(name))])
}

impl Life {
    fn new(setup: &Lossless) -> Rc<Self> {
        let folder = tempfile::tempdir().unwrap();
        let Lossless::Object(files) = field(setup, "files") else { panic!("no files") };
        for (name, value) in files {
            fs::write(at(&folder, &name.to_string_lossy()), string(value)).unwrap();
        }
        let part = |name: &str| (name.to_owned(), field(setup, name).clone());
        let clock = Arc::new(AtomicI64::new(NOW));
        Rc::new(Self {
            folder,
            timers: TestTimers::new(&clock),
            clock,
            world: RefCell::new(["net", "gateway", "server", "updater", "board"].map(part).into_iter().collect()),
            seen: RefCell::default(),
            machine: RefCell::default(),
            has_scan: Cell::default(),
            file_count: Cell::default(),
            answers: tokio::sync::Mutex::default(),
            network_turn: tokio::sync::Mutex::default(),
            open_requests: Cell::default(),
            older: RefCell::default(),
        })
    }

    fn make(self: &Rc<Self>) -> MachineGroup {
        let parts = Rc::new(Parts(self.clone()));
        let (clock, logs, changes) = (self.clock.clone(), self.clone(), self.clone());
        let machine = MachineGroup::new(GroupOptions {
            now: Arc::new(move || clock.load(Ordering::Relaxed)),
            log: Box::new(move |line| logs.seen.borrow_mut().logs.push(line.to_owned())),
            on_change: Box::new(move || changes.seen.borrow_mut().changes += 1),
            client: parts.clone(),
            timers: self.timers.clone(),
            system: "linux-x64".into(),
            updater: (self.part("updater") != Lossless::Null).then(|| parts.clone() as Rc<dyn GroupUpdater>),
            ..GroupOptions::new(
                &self.file("group.json"),
                AsbVersion { version: "1.26.0".into(), build: "b".repeat(40), build_at_ms: 1500 },
                "my pc!",
            )
        });
        machine.set_gateway(parts.clone());
        if self.part("server") != Lossless::Null {
            machine.set_server(parts);
        }
        self.has_scan.set(false);
        self.machine.replace(Some(machine.clone()));
        machine
    }

    async fn settle(&self) {
        let machine = self.machine.borrow().clone().unwrap();
        for _ in 0..3 {
            for _ in 0..300 {
                tokio::task::yield_now().await;
            }
            let _ = machine.status().await;
        }
    }

    async fn advance(&self, ms: i64) {
        let end = self.now() + ms;
        for _ in 0..10_000 {
            let due = {
                let mut pending = self.timers.pending.borrow_mut();
                let due = pending.iter().enumerate().filter(|(_, timer)| timer.at_ms <= end);
                let place = due.min_by_key(|(_, timer)| (timer.at_ms, timer.id)).map(|(place, _)| place);
                place.map(|place| pending.remove(place))
            };
            let Some(timer) = due else {
                self.clock.store(end, Ordering::Relaxed);
                return;
            };
            self.clock.fetch_max(timer.at_ms, Ordering::Relaxed);
            (timer.run)();
            self.settle().await;
        }
        panic!("the timers do not end");
    }
}

/// A life with what its steps keep.
struct Run {
    life: Rc<Life>,
    /// The random texts, and the words for them.
    secrets: Vec<(String, &'static str)>,
    last_tag: String,
}

impl Run {
    fn machine(&self) -> MachineGroup {
        self.life.machine.borrow().clone().unwrap()
    }

    async fn invite(&mut self) -> Outcome {
        let invitation = self.machine().invite().await?;
        self.secrets.push((link_values_of_any(&invitation.link), "<code>"));
        Ok(invitation.to_json())
    }

    fn look(&self) -> Lossless {
        let machine = self.machine();
        let member = |letter: &str| {
            let (pin, id) = (pin(letter), id(letter));
            array(
                [machine.is_member(&pin), machine.is_removed(&pin), machine.chat_older(&id), machine.phone_tools(&id)]
                    .map(flag),
            )
        };
        let phones = machine.phones().into_iter().map(|phone| {
            object([
                ("deviceId", text(&phone.device_id)),
                ("name", phone.name.into()),
                ("tokenHash", text(&phone.token_hash)),
            ])
        });
        let engines = machine.engines().into_iter().map(|engine| {
            object([
                ("machineId", text(&engine.machine_id)),
                ("name", text(&engine.name)),
                ("port", count(engine.port)),
                ("fingerprint", text(&engine.fingerprint)),
                ("addresses", engine.addresses),
            ])
        });
        let ids = machine.known_member_ids().map(|ids| {
            let mut ids: Vec<String> = ids.into_iter().collect();
            ids.sort();
            array(ids.iter().map(|id| text(id)))
        });
        let own = machine.own().map(|own| own_json(&own.machine_id, &own.name));
        let ready = [(true, false), (true, true), (false, false), (false, true)];
        object([
            ("members", array(["a", "b", "c", "d", "e"].map(member))),
            ("phones", array(phones)),
            ("engines", array(engines)),
            ("ids", or_null(ids)),
            ("name", text(&machine.self_name())),
            ("self", or_null(own)),
            ("sync", flag(machine.is_board_sync_on())),
            (
                "ready",
                array(ready.map(|(is_question, was_seen)| flag(machine.member_phone_ready(is_question, was_seen)))),
            ),
        ])
    }

    async fn perform(&mut self, step: &Lossless) -> Outcome {
        let life = self.life.clone();
        let of = |name: &str| field(step, name).clone();
        let words = |name: &str| string(&of(name));
        let letter = step.get("letter").map(string).unwrap_or_default();
        let (caller, member_id) = (pin(&letter), id(&letter));
        let status = |status: Result<GroupStatus, HttpError>| Ok(status?.json);
        let name = words("do");
        if name == "restart" {
            let old = life.machine.borrow().clone();
            if let Some(old) = old {
                old.stop().await;
                life.settle().await;
            }
            life.make().start().await?;
            return Ok(Lossless::Null);
        }
        let machine = self.machine();
        let row = || {
            let mut row = Row::default();
            row.set("machineId", member_id.clone());
            row.set("id", format!("m:{member_id}:t1"));
            row
        };
        match &*name {
            "advance" => life.advance(number(&of("ms")) as i64).await,
            "jump" => drop(life.clock.fetch_add(number(&of("ms")) as i64, Ordering::Relaxed)),
            "world" | "network" => {}
            "scan" => return Ok(text(&life.scan().to_json())),
            "sessions" => {
                let etag = match &*words("etag") {
                    "last" => self.last_tag.clone(),
                    etag => etag.to_owned(),
                };
                let reply = machine.sessions(Some(etag).filter(|etag| !etag.is_empty())).await?;
                if !reply.etag.is_empty() {
                    self.last_tag.clone_from(&reply.etag);
                }
                return Ok(array([count(reply.status), text(&reply.etag), text(&reply.body)]));
            }
            "look" => return Ok(self.look()),
            "invite" => return self.invite().await,
            "join" => {
                let group_id = machine.join_group(&words("link"), &words("name")).await?;
                return Ok(object([("joined", flag(true)), ("groupId", text(&group_id))]));
            }
            "peerJoin" => {
                if is_true(&of("invites")) {
                    let _ = self.invite().await;
                }
                let mut value = of("value");
                if value.get("code") == Some(&text("ok")) {
                    let code = self.secrets.iter().rfind(|(_, word)| *word == "<code>").map(|(code, _)| code.clone());
                    let code = code.unwrap_or_else(|| "x".repeat(27));
                    value = patched(&value, &object([("code", text(&code))]));
                }
                return peer_reply(machine.join(value, caller).await);
            }
            "seen" => {
                let query = url::form_urlencoded::parse(words("query").as_bytes()).into_owned().collect();
                machine.seen(caller, query).await;
            }
            "peerLeave" => return peer_reply(PeerRoutes::leave(&machine, caller).await),
            "remove" => return status(machine.remove(&words("machineId")).await),
            "leave" => {
                machine.leave_group().await?;
                return Ok(object([("left", flag(true))]));
            }
            "phonePaired" => machine.phone_paired(phone_of(&of("device"))).await,
            "phoneRevoked" => machine.phone_revoked(&words("id")).await,
            "settings" => {
                let Lossless::Object(change) = of("change") else { panic!("no change") };
                let change = change.iter().map(|(name, value)| (name.to_string_lossy(), is_true(value))).collect();
                return status(machine.set_settings(change).await);
            }
            "update" => return Ok(machine.update(&words("machineId")).await?.json),
            "peerUpdate" => return peer_reply(PeerRoutes::update(&machine, caller).await),
            "answerMember" => {
                let device = step.get("device").map(device_of);
                return peer_reply(Ok(machine.answer_member(&row(), of("answer"), device).await));
            }
            "sendMessage" => {
                let message = of("message");
                let Lossless::String(body) = field(&message, "text").clone() else { panic!("no text") };
                let file = |file: &Lossless| ClaimedFile {
                    file_id: String::new(),
                    name: string(field(file, "name")),
                    size: number(field(file, "size")) as u64,
                    path: life.file(&string(field(file, "file"))),
                };
                let files = list(&of("files")).iter().map(file).collect();
                let (message_id, device) = (string(field(&message, "messageId")), device_of(&of("device")));
                let is_from_board = is_true(&of("board"));
                let row = row();
                let sent = machine.send_phone_message(&row, &message_id, body, device, files, is_from_board);
                return peer_reply(Ok(sent.await));
            }
            "activity" => {
                let period = Period::from_name(&words("period")).unwrap();
                let member = |member: &MemberReport| {
                    let usage = member.usage();
                    let reply = super::oracle::activity_json(&ActivityReply {
                        messages: Arc::new(member.messages().messages),
                        usage: usage.usage,
                        scan: usage.scan.unwrap(),
                        sessions: Some(usage.sessions),
                    });
                    json!({ "machineId": member.machine_id, "name": member.name, "state": member.messages().state,
                        "lastReportAtMs": member.last_report_at_ms, "messages": reply["messages"], "usage": reply["usage"],
                        "sessions": reply["sessions"], "scan": reply["scan"] })
                };
                return Ok(machine.activity(period).await.iter().map(member).collect::<Value>().into());
            }
            "fetch" => {
                let options = of("options");
                let change = |mut call: PeerCall| {
                    if let Some(body) = options.get("body") {
                        call = call.post(body.clone());
                    }
                    if let Some(ms) = options.get("timeoutMs") {
                        call.timeout = Duration::from_millis(number(ms) as u64);
                    }
                    call.max_bytes = options.get("maxBytes").map_or(call.max_bytes, |bytes| number(bytes) as usize);
                    call
                };
                let reply = machine.fetch_from(&member_id, "/peer/v1/bridge", change).await;
                let reply = reply.map_err(|error| HttpError::new(500, error.message))?;
                return Ok(object([
                    ("status", count(reply.status)),
                    ("etag", text(&reply.etag)),
                    ("address", text(&reply.address)),
                    ("body", reply.body),
                ]));
            }
            "peerAnswer" => return peer_reply(machine.answer(of("value")).await),
            "peerChat" => {
                life.older.replace(step.get("older").cloned());
                let request = ChatRequest {
                    thread_id: words("threadId"),
                    tools: is_true(&of("tools")),
                    before: step.get("before").map(string),
                    limit: step.get("limit").map(|limit| number(limit) as u32),
                    board: is_true(&of("board")),
                };
                return peer_reply(machine.chat(request).await);
            }
            "peerMessage" => return peer_reply(machine.message(Some(of("value")), caller).await),
            "hello" => return Ok(machine.hello().await?),
            "group" => return Ok(PeerRoutes::group(&machine).await?),
            "peerPackage" => return text_reply(machine.package(Vec::new()).await),
            "peerActivity" => {
                let period = Period::from_name(&words("period")).unwrap();
                return text_reply(PeerRoutes::activity(&machine, period).await);
            }
            "board" => return peer_reply(machine.board(Some(of("value")), caller).await),
            "boardPull" => return peer_reply(machine.board_pull(number(&of("sinceMs")) as i64, caller).await),
            _ => panic!("no step {name}"),
        }
        Ok(Lossless::Null)
    }

    /// The state after a step, by the names of the generator.
    async fn state(&self, reply: Outcome) -> Vec<(&'static str, String)> {
        let (life, machine) = (&self.life, self.machine());
        let reply = reply.unwrap_or_else(|GroupError { status_code, message, suggestion }| {
            let has_status = status_code != 500;
            let fields = [
                ("error", if has_status { message.into() } else { text("*") }),
                ("statusCode", count(if has_status { status_code } else { 0 })),
            ];
            object(fields.into_iter().chain(suggestion.as_deref().map(|name| ("suggestion", text(name)))))
        });
        let status = machine.status().await.map_or_else(|error| text(&error.message), |status| status.json);
        let poller = |poller: Poller| {
            let state = poller.state();
            array([
                text(&state.member.machine_id),
                text(&state.member.name),
                state.member.addresses.clone(),
                count(state.member.port),
                flag(state.is_online),
                count(state.last_ok_at_ms as f64),
                or_null(state.sessions.as_ref().map(|sessions| count(sessions.rows.len() as f64))),
                text(&state.error),
                text(&state.last_address),
            ])
        };
        let mut names: Vec<String> = asb_core::folder::read_dir_sorted(&life.folder).unwrap();
        names.retain(|name| name != "f1");
        let files = names.iter().map(|name| (&**name, text(&life.read(name).unwrap())));
        let mut timers: Vec<i64> = life.timers.pending.borrow().iter().map(|timer| timer.at_ms - life.now()).collect();
        timers.sort_unstable();
        let seen = life.seen.take();
        let lines = |lines: &[String]| json_text(&array(lines.iter().map(|line| text(line))));
        let mut polls: BTreeMap<&str, u32> = BTreeMap::new();
        seen.polls.iter().for_each(|line| *polls.entry(line).or_default() += 1);
        let mut polls: Vec<String> = polls.into_iter().map(|(line, times)| format!("{times} {line}")).collect();
        polls.sort_by(|a, b| js::utf16_compare(a, b));
        vec![
            ("reply", json_text(&reply)),
            ("calls", lines(&seen.calls)),
            ("polls", lines(&polls)),
            ("logs", lines(&seen.logs)),
            ("acts", lines(&seen.acts)),
            ("changes", seen.changes.to_string()),
            ("status", json_text(&status)),
            ("pollers", json_text(&array(machine.pollers().into_iter().map(poller)))),
            ("files", json_text(&object(files))),
            ("timers", json_text(&array(timers.into_iter().map(|ms| count(ms as f64))))),
        ]
    }

    async fn step(&mut self, step: &Lossless) -> Vec<(&'static str, String)> {
        {
            let mut world = self.life.world.borrow_mut();
            if let Some(Lossless::Object(net)) = step.get("net") {
                for (letter, change) in net {
                    let letter = letter.to_string_lossy();
                    let own = patched(field(&world["net"], &letter), change);
                    let next = patched(&world["net"], &object([(&*letter, own)]));
                    world.insert("net".into(), next);
                }
            }
            for name in ["gateway", "server", "updater"] {
                if let Some(change) = step.get(name).filter(|_| world[name] != Lossless::Null) {
                    let next = patched(&world[name], change);
                    world.insert(name.into(), next);
                }
            }
            if let Some(board) = step.get("board").filter(|_| step.get("do") == Some(&text("world"))) {
                world.insert("board".into(), board.clone());
            }
        }
        let reply = self.perform(step).await;
        self.life.settle().await;
        let group = self.life.read("group.json").map(|group| js::parse(&group).unwrap());
        if let Some(group_id) = group.as_ref().and_then(|group| group["groupId"].as_str()) {
            let is_known = ["0123456789abcdef", &id("e")].contains(&group_id);
            if !is_known && !self.secrets.iter().any(|(secret, _)| secret == group_id) {
                self.secrets.push((group_id.to_owned(), "<group>"));
            }
        }
        let mut state = self.state(reply).await;
        for (_, value) in &mut state {
            for (secret, word) in &self.secrets {
                *value = value.replace(secret, word);
            }
        }
        state
    }
}

/// The code of a join link, also with addresses that a group cannot have.
fn link_values_of_any(link: &str) -> String {
    link.split('&').find_map(|part| part.strip_prefix("c=")).unwrap().to_owned()
}

/// The first difference of a life, with the step before it.
async fn differs(life: &Lossless) -> Option<String> {
    let mut run = Run { life: Life::new(life), secrets: Vec::new(), last_tag: String::new() };
    let mut wanted: BTreeMap<String, String> = BTreeMap::new();
    for (index, step) in list(field(life, "steps")).iter().enumerate() {
        let Lossless::Object(changes) = field(step, "wanted") else { panic!("no state") };
        wanted.extend(changes.iter().map(|(name, value)| (name.to_string_lossy(), string(value))));
        for (name, got) in run.step(step).await {
            // A log line and the text of an activity record have U+FFFD for half an emoji: the log goes to stderr, where 1.26.0 writes that too.
            let is_text = name == "logs" || (name == "reply" && field(step, "do") == &text("activity"));
            let is_same = is_text && got == wanted[name].replace("\\ud83d", "\u{fffd}");
            if let Some(difference) = difference(&got, &wanted[name]).filter(|_| !is_same) {
                let Lossless::Object(mut step) = step.clone() else { panic!("no step") };
                step.shift_remove(&Units::from("wanted"));
                let step: String = json_text(&Lossless::Object(step)).chars().take(600).collect();
                return Some(format!("step {index}, {name}: {step}{difference}"));
            }
        }
    }
    run.machine().stop().await;
    // The parts of a life hold its group.
    run.life.machine.take();
    None
}

#[test]
fn a_machine_group_lives_as_in_the_baseline() {
    let values = values("machine-group-steps.json");
    let lives = list(field(&values, "lives"));
    let mut failures = Vec::new();
    run(async {
        for (index, life) in lives.iter().enumerate() {
            failures.extend(differs(life).await.map(|difference| format!("life {index}, {difference}")));
        }
    });
    let count = failures.len();
    assert!(count == 0, "{count} of {}\n{}", lives.len(), failures[..count.min(6)].join("\n\n"));
}
