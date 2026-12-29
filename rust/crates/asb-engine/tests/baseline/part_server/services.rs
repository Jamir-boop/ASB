//! The made-up services: each one writes its call and what it got, and answers with a fixed value or the fault of the test.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::io;

use asb_core::activity::messages::ThreadFilter;
use asb_core::agy::request::{Decision, KeyOutcome};
use asb_core::hook_install::HookResult;
use asb_core::js::Units;
use asb_core::phone_files::{ClaimedFile, PhoneFiles, PhoneFilesOptions};
use asb_core::sources::{AppSource, SourceError};
use asb_core::usage::buckets::Period;
use asb_core::usage::ledger::ExportDocument;
use asb_engine::HttpError;
use asb_engine::gateway::{PeerReply, Right};
use asb_engine::group::{GroupError, GroupStatus, PeerDevice};
use asb_engine::open::OpenRequest;
use asb_engine::pending::Mark;
use asb_engine::relay::RelayError;
use asb_engine::relay::checks::{Outcome as SendOutcome, bound_reply};
use asb_engine::server::*;
use asb_engine::snapshot::SharedBoard;
use asb_engine::targets::{Binding, CallerSkills, GroupMember};
use asb_engine::usage::LocalFuture;
use tokio::sync::Semaphore;

use super::*;

/// The device that the test can deny a right.
pub(super) const DEVICE: &str = "a1b2c3d4e5f6";

pub(super) fn hex() -> String {
    "a".repeat(64)
}

/// The state of the services, which a test can change at any time.
pub(super) struct Fakes {
    /// `[name, ...arguments]`
    pub calls: RefCell<Vec<Value>>,
    /// `{ status, message, expose, suggestion }` by the name of the call; status 0 is an error without one.
    pub faults: RefCell<Value>,
    /// Another reply of a call.
    pub replies: RefCell<Map<String, Value>>,
    pub clock: TestClock,
    pub board: RefCell<Value>,
    pub loads: Cell<usize>,
    /// The switches: `answer`, `approve`, `message`, `sendText`, `running` (the relay), `paired`, `seen`, `memberReady`, `other` (another machine is in the
    /// group), `older` and `tools` (the chats of the members), and `denied` (rights).
    pub switches: RefCell<Value>,
    /// The random IDs in their order: the requests, the binds, and the files.
    pub ids: RefCell<Vec<String>>,
    /// The message IDs of the binds, the last one first.
    pub messages: RefCell<Vec<String>>,
    /// The open questions and approvals, with the service `questions`.
    pub requests: OnceCell<RequestStore>,
    /// The calls with these names wait.
    held: RefCell<HashMap<String, Rc<Semaphore>>>,
}

/// The error of a made-up service.
pub(super) struct Fault {
    status: Option<u16>,
    message: String,
    is_shown: bool,
    suggestion: Option<String>,
}

impl From<Fault> for HttpError {
    fn from(fault: Fault) -> Self {
        let error = Self::new(fault.status.unwrap_or(500), fault.message);
        if fault.is_shown { error.exposed() } else { error }
    }
}

impl From<Fault> for GroupError {
    fn from(fault: Fault) -> Self {
        Self {
            status_code: fault.status.unwrap_or(500),
            message: (&*fault.message).into(),
            suggestion: fault.suggestion.filter(|name| !name.is_empty()),
        }
    }
}

impl From<Fault> for SourceError {
    fn from(fault: Fault) -> Self {
        match fault.status {
            Some(400) => Self::Invalid(fault.message),
            Some(_) => Self::Changed,
            None => Self::Io(fault.into()),
        }
    }
}

impl From<Fault> for LoadError {
    fn from(fault: Fault) -> Self {
        Self::new(fault.message)
    }
}

impl From<Fault> for io::Error {
    fn from(fault: Fault) -> Self {
        Self::other(fault.message)
    }
}

impl From<Fault> for RelayError {
    fn from(fault: Fault) -> Self {
        Self { code: "relay-unavailable".to_owned(), message: fault.message, status: fault.status }
    }
}

impl From<Fault> for BindRefusal {
    fn from(_: Fault) -> Self {
        Self::default()
    }
}

impl From<Fault> for OpenError {
    fn from(fault: Fault) -> Self {
        Self(fault.message)
    }
}

impl Fakes {
    pub(super) fn new(clock: TestClock, board: Value) -> Self {
        Self {
            calls: RefCell::default(),
            faults: RefCell::new(json!({})),
            replies: RefCell::default(),
            clock,
            board: RefCell::new(board),
            loads: Cell::default(),
            switches: RefCell::new(json!({ "paired": true, "seen": true, "running": true })),
            ids: RefCell::default(),
            messages: RefCell::default(),
            requests: OnceCell::new(),
            held: RefCell::default(),
        }
    }

    pub(super) fn is_on(&self, name: &str) -> bool {
        self.switches.borrow()[name] == true
    }

    pub(super) fn turn(&self, name: &str, value: impl Into<Value>) {
        self.switches.borrow_mut()[name] = value.into();
    }

    pub(super) fn fail(&self, name: &str, status: u16, message: &str) {
        self.faults.borrow_mut()[name] =
            json!({ "status": status, "message": message, "expose": status == 400, "suggestion": "" });
    }

    /// Each call with this name waits from now on.
    pub(super) fn hold(&self, name: &str) {
        self.held.borrow_mut().insert(name.to_owned(), Rc::new(Semaphore::new(0)));
    }

    pub(super) fn release(&self, name: &str) {
        let held = self.held.borrow_mut().remove(name).expect("a held call");
        held.add_permits(100);
    }

    /// The wait of a call that starts now.
    fn gate(&self, name: &str) -> impl Future<Output = ()> + use<> {
        let held = self.held.borrow().get(name).cloned();
        async move {
            if let Some(held) = held {
                drop(held.acquire().await);
            }
        }
    }

    fn log(&self, name: &str, arguments: Value) {
        let mut call = vec![Value::from(name)];
        call.extend(arguments.as_array().unwrap().iter().cloned());
        self.calls.borrow_mut().push(call.into());
    }

    fn call(&self, name: &str, arguments: Value, reply: Value) -> Result<Value, Fault> {
        self.log(name, arguments);
        let fault = &self.faults.borrow()[name];
        if fault.is_null() {
            return Ok(self.replies.borrow().get(name).cloned().unwrap_or(reply));
        }
        Err(Fault {
            status: fault["status"].as_u64().filter(|status| *status > 0).map(|status| status.try_into().unwrap()),
            message: str(&fault["message"]).to_owned(),
            is_shown: fault["expose"] == true,
            suggestion: fault["suggestion"].as_str().map(str::to_owned),
        })
    }
}

/// All services. A copy has the same state.
#[derive(Clone)]
pub(super) struct Services(pub Rc<Fakes>);

/// What a service answers in the form of its type.
type Answers<T, E> = LocalFuture<Result<T, E>>;

impl Services {
    fn run<T: 'static, E: From<Fault> + 'static>(
        &self,
        name: &str,
        arguments: Value,
        reply: Value,
        read: fn(Value) -> T,
    ) -> Answers<T, E> {
        let result = self.0.call(name, arguments, reply);
        let gate = self.0.gate(name);
        Box::pin(async move {
            gate.await;
            result.map(read).map_err(E::from)
        })
    }

    fn json<E: From<Fault> + 'static>(&self, name: &str, arguments: Value, reply: Value) -> Answers<Lossless, E> {
        self.run(name, arguments, reply, Lossless::from)
    }

    fn value(&self, name: &str, arguments: Value, reply: Value) -> Outcome<Value> {
        self.run(name, arguments, reply, |value| value)
    }

    pub(super) fn board(&self) -> Answers<Board, LoadError> {
        self.0.loads.set(self.0.loads.get() + 1);
        let result = self.0.call("load", json!([]), Value::Null);
        // A held scan has the rows of its start.
        let board = board_of(&self.0.board.borrow(), self.0.clock.now());
        let gate = self.0.gate("load");
        Box::pin(async move {
            gate.await;
            result.map(|_| board).map_err(LoadError::from)
        })
    }

    /// Gives the engine the services with these names.
    pub(super) fn give(
        &self,
        names: &[String],
        folder: &TempDir,
        snapshot: &mut SnapshotOptions,
        options: &mut ServerOptions,
    ) {
        let own = self.clone();
        snapshot.sources_revision = Rc::new(move || {
            let result = own.0.call("revision", json!([]), hex().into());
            Box::pin(async { result.map(|value| Some(str(&value).to_owned())).map_err(LoadError::from) })
        });
        options.app_version = "1.26.0".to_owned();
        options.root_dir = "/made-up/asb".to_owned();
        options.sources_path = "/made-up/sources.json".to_owned();
        // A tick or a scan of the open requests is a step of its own test.
        options.question_tick = Duration::from_secs(1_000_000);
        for switch in ["answer", "approve", "message", "sendText"] {
            let own = self.0.clone();
            let is_ready: Rc<dyn Fn() -> bool> = Rc::new(move || own.is_on(switch));
            match switch {
                "answer" => options.answer_ready = is_ready,
                "approve" => options.approve_ready = is_ready,
                "sendText" => options.send_text_ready = is_ready,
                _ => options.message_ready = is_ready,
            }
        }
        let (own, seen, open) = (self.clone(), self.clone(), self.clone());
        options.phone_paired = Rc::new(move || {
            let is_paired = own.0.is_on("paired");
            own.run("phonePaired", json!([]), is_paired.into(), |value| value == true)
        });
        options.phone_seen_within = Rc::new(move |ms| {
            let is_seen = seen.0.is_on("seen");
            seen.run("phoneSeen", json!([ms]), is_seen.into(), |value| value == true)
        });
        options.open_row = Rc::new(move |row, request| open.open(&row, &request));
        options.machine_id = Rc::new(|| "fedcba9876543210".to_owned());
        let own = self.clone();
        options.read_sources = Rc::new(move || {
            let read = |list: Value| list.as_array().unwrap().iter().map(AppSource::from_fields).collect();
            own.run("readSources", json!([]), json!([{ "id": "codex" }]), read)
        });
        for name in names {
            let own = self.clone();
            match name.as_str() {
                "stop" => options.on_stop = Some(Rc::new(move || own.0.log("stop", json!([])))),
                "machines" => {
                    options.panel_machines = Some(Rc::new(move || {
                        let machines = json!([
                            { "id": "alpha", "name": "Alpha é", "self": true, "online": true },
                            { "id": "bravo", "name": "Bravo", "self": false, "online": false },
                        ]);
                        own.run("machines", json!([]), machines, |list| {
                            list.as_array().unwrap().iter().map(machine).collect()
                        })
                    }));
                }
                "rows" => options.rows = Some(Rc::new(own)),
                "sources" => options.sources = Some(Rc::new(own)),
                "phone" => {
                    let mut files = PhoneFilesOptions::new(at(folder, "phone-files"));
                    let clock = self.0.clock.clock();
                    files.now = Box::new(move || clock());
                    options.phone = Some(Rc::new(Phone { own, files: PhoneFiles::new(files).unwrap() }));
                }
                "bind" => options.bind_row = Some(Rc::new(move |bind| own.bind(bind))),
                "typed" => {
                    options.type_answer = Some(Rc::new(move |row, answer, at_ms| own.type_answer(&row, answer, at_ms)));
                }
                "hooks" => {
                    let codex = self.clone();
                    let read = |list: Value| -> Vec<HookResult> {
                        let hook = |hook: &Value| HookResult { dir: str(&hook["dir"]).to_owned(), state: "installed" };
                        list.as_array().unwrap().iter().map(hook).collect()
                    };
                    let list = json!([{ "dir": "/made-up", "state": "installed" }]);
                    options.claude_hook_status =
                        Some(Rc::new(move || own.run("claudeHook", json!([]), list.clone(), read)));
                    options.codex_hook_status =
                        Some(Rc::new(move || codex.run("codexHook", json!([]), json!([]), read)));
                }
                "group" => options.group = Some(Rc::new(own)),
                "relay" => options.relay = Some(Rc::new(own)),
                "bridge" => options.bridge = Some(Rc::new(own)),
                "messages" => options.messages = Some(Rc::new(own)),
                "usage" => options.usage = Some(Rc::new(own)),
                "backup" => options.usage_backup = Some(Rc::new(own)),
                "agent" => options.agent = Some(Rc::new(own)),
                "questions" => {
                    let store = RequestStore::new(self.0.clock.clock(), Duration::from_secs(5));
                    options.requests = Some(self.0.requests.get_or_init(|| store).clone());
                }
                "watchAgy" => {
                    options.watch_agy = Some(Rc::new(move |id, session, approval| {
                        own.0.ids.borrow_mut().push(id.to_owned());
                        own.0.log("watchAgy", json!([id, session, approval.to_value()]));
                        if own.0.is_on("isTalk") {
                            own.0.requests.get().unwrap().set_on_screen(id, true);
                        }
                        Some(Box::new(AgyWatch(own.0.clone(), id.to_owned())))
                    }));
                }
                name => panic!("{name}"),
            }
        }
    }

    fn bind(&self, bind: RowBind) -> LocalFuture<Result<Binding, BindRefusal>> {
        let RowBind { reference, message_id, remaining_ms } = bind;
        self.0.ids.borrow_mut().push(message_id.clone());
        self.0.messages.borrow_mut().insert(0, message_id.clone());
        let reply =
            self.json::<BindRefusal>("bind", json!([reference, message_id, remaining_ms]), json!({ "ok": true }));
        Box::pin(async move {
            let reply = reply.await?.to_value();
            if reply["ok"] == true {
                return Ok(Binding { msg_id: Some(message_id), ..binding() });
            }
            let codes = ["not-live", "ambiguous-source", "wake-refused", "target-unavailable"];
            let code = codes.into_iter().find(|code| reply["code"] == *code).unwrap();
            Err(BindRefusal { code, message: reply["message"].as_str().map(str::to_owned) })
        })
    }

    fn type_answer(&self, row: &Row, answer: TypedAnswer, at_ms: i64) -> LocalFuture<io::Result<KeyOutcome>> {
        let text = |units: &Units| units.to_string_lossy();
        let content = match answer {
            TypedAnswer::Items(questions, items) => {
                let labels = |list: &[Units]| list.iter().map(text).collect::<Vec<_>>();
                let questions: Vec<Value> = questions
                    .iter()
                    .map(|item| json!([text(&item.question), labels(&item.options), item.multi_select]))
                    .collect();
                let item = |item: &asb_core::agy::request::AnswerItem| {
                    json!([labels(&item.selected), item.other.as_ref().map(text)])
                };
                json!([questions, items.iter().map(item).collect::<Vec<_>>()])
            }
            TypedAnswer::Decision(approval, decision) => {
                let display: Vec<Value> =
                    approval.display.iter().map(|item| json!([item.label, text(&item.text)])).collect();
                let decision = match decision {
                    Decision::Allow => "allow",
                    Decision::AllowAlways => "allow_always",
                    Decision::Deny => "deny",
                };
                json!([approval.title, display, decision])
            }
        };
        self.run("typed", json!([row.text(key::ID), content, at_ms]), "done".into(), |outcome| match str(&outcome) {
            "done" => KeyOutcome::Done,
            "failed" => KeyOutcome::Failed,
            "closed" => KeyOutcome::Closed,
            "no-form" => KeyOutcome::NoForm,
            _ => KeyOutcome::Unknown,
        })
    }

    /// A reply of another machine. It has no fault, as the group of the engine.
    fn peer(&self, name: &str, arguments: Value, done: &str) -> LocalFuture<PeerReply> {
        let reply = json!({ "status": 200, "body": { done: true } });
        let reply = self.run::<_, HttpError>(name, arguments, reply, peer_reply);
        Box::pin(async { reply.await.unwrap() })
    }

    fn open(&self, row: &BoardRow, request: &OpenRequest) -> LocalFuture<Result<Opened, OpenError>> {
        let id = row.row().text(key::ID).to_owned();
        assert_eq!(request.launcher, "");
        let raise = match &*id {
            "one" => Some(Raise::App("one.desktop".to_owned())),
            "claude" => Some(Raise::Window { pid: 5, title: None }),
            "resume" => Some(Raise::Window { pid: 5, title: Some("Made up".to_owned()) }),
            _ => None,
        };
        let result = self.0.call("open", json!([id, request.activation_token, request.via]), Value::Null);
        let gate = self.0.gate("open");
        Box::pin(async move {
            gate.await;
            result?;
            Ok(Opened { method: "made-up".to_owned(), raise })
        })
    }

    fn agent(&self, name: &str, body: Value, board: &SharedBoard) -> Outcome<Lossless> {
        let threads = board.borrow().threads.len();
        self.json(name, json!([body, threads]), json!({ "apiVersion": 1, "ok": true, "name": name }))
    }
}

fn machine(fields: &Value) -> GroupMember {
    GroupMember {
        machine_id: str(&fields["id"]).to_owned(),
        name: str(&fields["name"]).to_owned(),
        is_online: fields["online"] == true,
        is_self: fields["self"] == true,
    }
}

fn binding() -> Binding {
    Binding {
        registry_home: "/made-up/sessions".to_owned(),
        runtime_session_id: "runtime".to_owned(),
        pid: 42,
        proc_start: "100".to_owned(),
        messaging_socket_path: "/made-up.sock".to_owned(),
        msg_id: None,
        host_session_id: None,
        expires_at_ms: 0.0,
    }
}

fn peer_reply(reply: Value) -> PeerReply {
    PeerReply { status: reply["status"].as_u64().unwrap().try_into().unwrap(), body: reply["body"].clone().into() }
}

struct AgyWatch(Rc<Fakes>, String);

impl Drop for AgyWatch {
    fn drop(&mut self) {
        self.0.log("watchEnd", json!([self.1]));
    }
}

impl RowActions for Services {
    fn mark(&self, row: BoardRow, mark: Mark, now_ms: i64) -> Outcome<()> {
        let id = row.row().text(key::ID).to_owned();
        let time = |until_ms: Option<f64>| until_ms.map_or(Value::Null, js::number);
        let (name, call) = match mark {
            Mark::Unread => ("unread", json!([id, "unread"])),
            Mark::Read => ("read", json!([id, "read"])),
            Mark::Drawer { until_ms } => ("drawer", json!([id, "drawer", time(until_ms), now_ms])),
            Mark::Mute { until_ms } => ("mute", json!([id, "mute", time(until_ms), now_ms])),
            Mark::Discard { is_on, is_next } => ("discard", json!([id, "discard", is_on, is_next])),
        };
        let result = self.0.call("mark", call, Value::Null);
        Box::pin(async move {
            result?;
            row.row_mut().set("marked", name);
            Ok(())
        })
    }

    fn pin(&self, row: BoardRow, change: PinChange) -> Outcome<Vec<String>> {
        let id = row.row().text(key::ID).to_owned();
        let (name, target) = match change {
            PinChange::Pin => ("pin", None),
            PinChange::Unpin => ("unpin", None),
            PinChange::Up => ("up", None),
            PinChange::Down => ("down", None),
            PinChange::Before(target) => ("before", Some(target)),
            PinChange::After(target) => ("after", Some(target)),
        };
        self.run("pin", json!([id, name, target]), json!([id, "two"]), |order| {
            order.as_array().unwrap().iter().map(|id| str(id).to_owned()).collect()
        })
    }

    fn set_persistent_unread(&self, is_on: bool, board: SharedBoard) -> Outcome<()> {
        self.run("setUnread", json!([is_on, board.borrow().threads.len()]), Value::Null, drop)
    }
}

fn text_of(value: Value) -> String {
    str(&value).to_owned()
}

impl SourceActions for Services {
    fn list(&self, board: SharedBoard) -> Outcome<Lossless> {
        self.json("list", json!([board.borrow().threads.len()]), json!({ "revision": hex(), "sources": [] }))
    }

    fn update(&self, source: Lossless, revision: Option<String>) -> LocalFuture<Result<String, SourceError>> {
        self.run("update", json!([source.to_value(), revision]), "c".repeat(64).into(), text_of)
    }

    fn remove(&self, id: String, revision: Option<String>) -> LocalFuture<Result<String, SourceError>> {
        self.run("remove", json!([id, revision]), "c".repeat(64).into(), text_of)
    }
}

/// The phone gateway with a real folder of files.
struct Phone {
    own: Services,
    files: PhoneFiles,
}

fn phone_status() -> Value {
    json!({ "enabled": true, "port": 4630, "devices": [] })
}

impl PhoneActions for Phone {
    fn status(&self) -> Outcome<Lossless> {
        self.own.json("phoneStatus", json!([]), phone_status())
    }

    fn update_settings(&self, value: Lossless) -> Outcome<Lossless> {
        self.own.json("phoneSettings", json!([value.to_value()]), phone_status())
    }

    fn update_device_permissions(&self, id: String, rights: Lossless) -> Outcome<Lossless> {
        self.own.json("phoneRights", json!([id, rights.to_value()]), phone_status())
    }

    fn revoke_device(&self, id: String) -> Outcome<Lossless> {
        self.own.json("phoneRevoke", json!([id]), phone_status())
    }

    fn create_pairing(&self) -> Outcome<Lossless> {
        self.own.json("phonePairing", json!([]), json!({ "uri": "asb://pair", "expiresAtMs": 5 }))
    }

    fn files(&self) -> Option<PhoneFiles> {
        Some(self.files.clone())
    }

    fn device_denial(&self, id: &str, right: Right) -> Option<&'static str> {
        let name = match right {
            Right::Answer => "answer",
            Right::Approve => "approve",
            Right::Message => "message",
        };
        let switches = self.own.0.switches.borrow();
        let is_denied =
            id == DEVICE && switches["denied"].as_array().is_some_and(|rights| rights.contains(&name.into()));
        is_denied.then_some("Not for this phone.")
    }
}

type Grouped = LocalFuture<Result<Lossless, GroupError>>;

impl GroupActions for Services {
    fn status(&self) -> LocalFuture<Result<GroupStatus, GroupError>> {
        let other = if self.0.is_on("other") { vec![json!({ "machineId": "bravo", "isSelf": false })] } else { vec![] };
        let members = [vec![json!({ "machineId": "alpha", "isSelf": true })], other].concat();
        self.run("groupStatus", json!([]), json!({ "groupId": "x", "members": members }), |json| {
            let member = |fields: &Value| GroupMember {
                machine_id: str(&fields["machineId"]).to_owned(),
                is_self: fields["isSelf"] == true,
                ..GroupMember::default()
            };
            let members = json["members"].as_array().unwrap().iter().map(member).collect();
            GroupStatus { members, json: json.into() }
        })
    }

    fn invite(&self) -> Grouped {
        self.json("invite", json!([]), json!({ "link": "asb://join" }))
    }

    fn join(&self, link: String, name: String) -> Grouped {
        self.json("join", json!([link, name]), json!({ "joined": true }))
    }

    fn remove(&self, machine_id: String) -> Grouped {
        self.json("removeMember", json!([machine_id]), json!({ "members": [] }))
    }

    fn leave(&self) -> Grouped {
        self.json("leave", json!([]), json!({ "left": true }))
    }

    fn set_settings(&self, change: Vec<(String, bool)>) -> Grouped {
        let change: Map<String, Value> = change.into_iter().map(|(name, value)| (name, value.into())).collect();
        self.json("groupSettings", json!([change]), json!({ "members": [] }))
    }

    fn update(&self, machine_id: String) -> Grouped {
        self.json("updateMember", json!([machine_id]), json!({ "started": true }))
    }

    fn member_phone_ready(&self, is_question: bool, was_seen: bool) -> bool {
        self.0.log("memberReady", json!([if is_question { "question" } else { "approval" }, was_seen]));
        self.0.is_on("memberReady")
    }

    fn answer_member(&self, row: Row, answer: Lossless, device: Option<PeerDevice>) -> LocalFuture<PeerReply> {
        let device = device.map(|device| js::stringify_lossless(&device.to_json()));
        self.peer("answerMember", json!([row.text(key::ID), js::stringify_lossless(&answer), device]), "answered")
    }

    fn send_phone_message(&self, row: Row, message: PhoneMessage) -> LocalFuture<PeerReply> {
        let body = [("messageId", (&*message.message_id).into()), ("text", message.text)];
        let body = body.map(|(name, text): (&str, Units)| (name.into(), Lossless::String(text)));
        let file = |file: &ClaimedFile| json!([file.name, file.size]);
        let call = json!([
            row.text(key::ID),
            js::stringify_lossless(&Lossless::Object(body.into_iter().collect())),
            js::stringify_lossless(&message.device.to_json()),
            message.files.iter().map(file).collect::<Vec<_>>(),
            message.is_from_board,
        ]);
        self.peer("sendPhoneMessage", call, "sent")
    }

    fn fetch_chat(&self, machine_id: String, path: String) -> LocalFuture<Option<PeerReply>> {
        let turn = json!({ "role": "user", "text": "Made up \u{1f600}", "atMs": 1, "cut": false });
        let body = json!({ "api": 1, "threadId": "one", "turns": [turn], "more": true, "older": "made-up.cursor" });
        let reply = json!({ "status": 200, "body": body });
        let reply = self.run::<_, HttpError>("fetchMember", json!([machine_id, path]), reply, peer_reply);
        Box::pin(async { reply.await.ok() })
    }

    fn chat_older(&self, _: &str) -> bool {
        self.0.is_on("older")
    }

    fn phone_tools(&self, _: &str) -> bool {
        self.0.is_on("tools")
    }
}

impl RelayActions for Services {
    fn homes(&self, sources: Vec<AppSource>) -> Outcome<Lossless> {
        let ids: Vec<String> = sources.iter().map(|source| source.units("id").to_string_lossy()).collect();
        self.json("homes", json!([ids]), json!({ "homes": [] }))
    }

    fn remote_peers(&self) -> Lossless {
        json!({ "peers": [] }).into()
    }

    fn send_receipt(&self, body: Lossless, on_phone_drop: OnPhoneDrop) -> LocalFuture<PeerReply> {
        let drop_id = body.get("drop").map_or("gone".into(), |id| str(&id.to_value()).to_owned());
        let reason = match body.get("reason") {
            Some(Lossless::String(reason)) => reason.clone(),
            _ => "made up".into(),
        };
        on_phone_drop(&drop_id, &reason);
        let logged = if self.0.is_on("isTalk") { json!(js::stringify_lossless(&body)) } else { body.to_value() };
        self.0.log("receipt", json!([logged]));
        Box::pin(async { PeerReply::new(202, json!({ "received": true })) })
    }

    fn send(&self, body: Lossless) -> LocalFuture<PeerReply> {
        self.0.log("send", json!([body.to_value()]));
        Box::pin(async { PeerReply::new(409, json!({ "error": "Made up." })) })
    }

    fn status(&self) -> Lossless {
        let reply = self.0.replies.borrow().get("relayStatus").cloned();
        reply.unwrap_or_else(|| json!({ "state": "running" })).into()
    }

    fn is_running(&self) -> bool {
        self.0.is_on("running")
    }

    fn deliver_bound_phone(
        &self,
        binding: Binding,
        sender: Lossless,
        message: Lossless,
        phone_input: Units,
    ) -> LocalFuture<Result<SendOutcome, RelayError>> {
        let texts = [&sender, &message, &phone_input.into()].map(js::stringify_lossless);
        let call = json!([binding.msg_id, texts[0], texts[1], texts[2]]);
        self.run("deliver", call, json!({ "outcome": "submitted" }), |reply| bound_reply(&reply.into()).unwrap())
    }
}

impl BridgeActions for Services {
    fn status(&self, is_forced: bool) -> Outcome<Lossless> {
        self.json("bridgeStatus", json!([is_forced]), json!({ "api": 1 }))
    }

    fn install(&self, body: Lossless) -> LocalFuture<io::Result<PeerReply>> {
        self.run("bridgeInstall", json!([body.to_value()]), json!({ "ok": true }), |body| PeerReply::new(202, body))
    }
}

impl MessageActions for Services {
    fn report(&self, period: Period, with_labels: bool) -> LocalFuture<Result<Value, LoadError>> {
        let report = json!({ "period": period.name(), "nowMs": self.0.clock.now(), "rows": ["é"] });
        self.run("report", json!([period.name(), with_labels]), report, |value| value)
    }

    fn thread(
        &self,
        period: Period,
        filter: ThreadFilter,
        limit: usize,
    ) -> LocalFuture<Result<Option<Value>, LoadError>> {
        let mut query = json!({ "limit": limit });
        let more = match &filter {
            ThreadFilter::Pair(a, b) => json!({ "a": a, "b": b }),
            ThreadFilter::Seat(seat) => json!({ "seat": seat }),
            ThreadFilter::Status(status) => json!({ "status": status.name() }),
            ThreadFilter::All(None) => json!({ "all": true }),
            ThreadFilter::All(Some((from, to))) => {
                json!({ "all": true, "from": js::number(*from), "to": js::number(*to) })
            }
        };
        query.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        // A time thread outside the period.
        let is_outside = query["from"] == 5;
        let reply = if is_outside { Value::Null } else { json!({ "period": period.name(), "messages": [] }) };
        self.run("thread", json!([period.name(), query]), reply, |value| Some(value).filter(|value| !value.is_null()))
    }
}

impl UsageActions for Services {
    fn report(&self, period: Period) -> Outcome<Value> {
        let report = json!({ "period": period.name(), "nowMs": self.0.clock.now(), "hours": [1, 2] });
        self.value("usage", json!([period.name()]), report)
    }

    fn export_all(&self) -> Outcome<ExportDocument> {
        let read = |_| ExportDocument { exported_at_ms: 5.0, machines: Vec::new() };
        self.run("exportAll", json!([]), Value::Null, read)
    }

    fn import_all(&self, document: Value) -> Outcome<Value> {
        self.value("importAll", json!([document]), json!({ "machines": [] }))
    }
}

impl BackupActions for Services {
    fn status(&self) -> Outcome<Value> {
        self.value("backupStatus", json!([]), json!({ "enabled": true }))
    }

    fn save_settings(&self, body: Value) -> Outcome<Value> {
        self.value("backupSettings", json!([body]), json!({ "enabled": false }))
    }

    fn run_now(&self) -> Outcome<Value> {
        self.value("backupNow", json!([]), json!({ "made": {} }))
    }
}

fn caller(caller: &TaskCaller) -> Value {
    json!({ "runtimeSessionId": caller.runtime_session_id, "configDir": caller.config_dir })
}

fn add_skills(body: &mut Value, skills: CallerSkills) {
    for (name, is_on) in [("pipeProof", skills.pipe_proof), ("hostCheck", skills.host_check)] {
        if is_on {
            body[name] = true.into();
        }
    }
}

fn resolve(request: &ResolveRequest) -> Value {
    let mut body = json!({ "reference": request.reference });
    for (name, value) in [("sourceId", &request.source_id), ("configDir", &request.config_dir)] {
        if let Some(value) = value {
            body[name] = value.as_str().into();
        }
    }
    body
}

impl AgentActions for Services {
    fn resolve_session(&self, request: ResolveRequest, board: SharedBoard) -> Outcome<Lossless> {
        self.agent("resolveSession", resolve(&request), &board)
    }

    fn open_session(&self, request: ResolveRequest, board: SharedBoard) -> Outcome<Lossless> {
        self.agent("openSession", resolve(&request), &board)
    }

    fn resolve_bound(&self, request: BoundRequest, board: SharedBoard) -> Outcome<Lossless> {
        let mut body = json!({
            "reference": request.reference,
            "caller": caller(&request.caller),
            "msgId": request.message_id,
            "remainingMs": js::number(request.remaining_ms),
        });
        add_skills(&mut body, request.skills);
        self.agent("resolveBound", body, &board)
    }

    fn list_references(&self, request: ListRequest, board: SharedBoard) -> Outcome<Lossless> {
        let mut body = json!({ "caller": caller(&request.caller) });
        add_skills(&mut body, request.skills);
        if request.is_compact {
            body["compact"] = true.into();
        }
        self.agent("listReferences", body, &board)
    }

    fn send_member(&self, request: MemberSend, board: SharedBoard) -> Outcome<Lossless> {
        let body = json!({
            "reference": request.reference,
            "caller": caller(&request.caller),
            "mode": request.mode,
            "message": request.message.to_value(),
            "remainingMs": js::number(request.remaining_ms),
        });
        self.agent("sendMember", body, &board)
    }
}
