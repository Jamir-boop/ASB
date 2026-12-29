//! The relay and the updater against `fixtures/machine-relay.json`, which `fixtures/make-machine-relay.mjs` made with the baseline: the checks of the
//! bodies, whole lives of a supervisor with all that it sends, and whole lives of an updater with all that it writes.

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::LazyLock;

use asb_core::machine_group::{AsbVersion, object, text};
use asb_core::machine_update::{sha256_hex, write_update_state};
use asb_engine::group::version::newer_asb;
use asb_engine::group::{GroupError, GroupUpdater as _};
use asb_engine::relay::checks::*;
use asb_engine::relay::outbox::OutboxError;
use asb_engine::update::{MachineUpdate, install_kind};
use regex::Regex;

use super::update::{Updater, asb, build, programs};
use super::*;

/// The lives that run at the same time.
const AT_ONCE: usize = 20;

fn values() -> Lossless {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    let folder = std::env::var("ASB_MACHINE_RELAY_DIR").unwrap_or_else(|_| default.into());
    read_json(&fs::read_to_string(format!("{folder}/machine-relay.json")).unwrap())
}

fn list(value: &Lossless) -> &[Lossless] {
    let Lossless::Array(items) = value else { panic!("no list: {}", text_of(value)) };
    items
}

fn string(value: &Lossless) -> String {
    let Lossless::String(text) = value else { panic!("no text: {}", text_of(value)) };
    text.to_string_lossy()
}

fn number(value: &Lossless) -> i64 {
    let Lossless::Number(number) = value else { panic!("no number: {}", text_of(value)) };
    *number as i64
}

/// `null` for no key.
fn field<'a>(value: &'a Lossless, name: &str) -> &'a Lossless {
    value.get(name).unwrap_or(&Lossless::Null)
}

fn is_true(value: &Lossless) -> bool {
    *value == Lossless::Bool(true)
}

/// The text with its short forms: `@x*70@` is 70 times `x`.
fn expand(text: &str) -> String {
    static SHORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@(.)\*(\d+)@").unwrap());
    let long = |parts: &regex::Captures| parts[1].repeat(parts[2].parse().unwrap());
    SHORT.replace_all(text, long).into_owned()
}

/// The JSON text of a case.
fn read(value: &Lossless) -> Lossless {
    read_json(&expand(&string(value)))
}

#[test]
fn the_checks_of_the_bodies_are_the_ones_of_the_baseline() {
    let values = values();
    let is = |is_valid| Lossless::Bool(is_valid);
    let check = |table: &str, value: &Lossless| match table {
        "relayBody" => is(valid_relay_body(value, false)),
        "relayBodyWithMachine" => is(valid_relay_body(value, true)),
        "resolveRequest" => is(valid_resolve_request(value, A)),
        "resolveReply" => is(resolve_reply(value).is_some()),
        "deliverRequest" => is(valid_deliver_request(value, A)),
        "deliverReply" => is(deliver_reply(value).is_some()),
        "boundReply" => is(bound_reply(value).is_some()),
        "receiptBody" => is(valid_receipt_body(value)),
        "receiptRequest" => is(valid_receipt_request(value)),
        "relayReply" => is(valid_relay_reply(value)),
        "peerList" => {
            let peer = |peer: &Peer| {
                object([
                    ("sessionId", text(&peer.session_id)),
                    ("name", peer.name.clone().into()),
                    ("agent", text(&peer.agent)),
                    ("status", peer.status.clone().into()),
                    ("remoteControl", Lossless::Bool(peer.remote_control)),
                ])
            };
            let list = peer_list(value).map(|peers| Lossless::Array(peers.iter().map(peer).collect()));
            list.map_or(Lossless::Null, |list| text(&sha256_hex(text_of(&list).as_bytes())))
        }
        other => panic!("{other}"),
    };
    let Lossless::Object(tables) = field(&values, "checks") else { panic!("no tables") };
    for (table, cases) in tables {
        let table = table.to_string_lossy();
        assert!(list(cases).len() >= 500);
        for case in list(cases) {
            let [value, wanted] = list(case) else { panic!("no case") };
            assert_eq!(check(&table, &read(value)), *wanted, "{table}: {}", string(value));
        }
    }
    for case in list(field(&values, "outcomes")) {
        let [status, body, wanted] = list(case) else { panic!("no case") };
        let reply = ClientReply {
            status: number(status) as u16,
            etag: String::new(),
            body: read(body),
            address: String::new(),
        };
        assert_eq!(text_of(&member_outcome(reply)), string(wanted), "{}", text_of(case));
    }
}

#[test]
fn the_compare_rule_and_the_kinds_of_an_install_are_the_ones_of_the_baseline() {
    let values = values();
    let version = |value: &Lossless| AsbVersion {
        version: string(field(value, "asbVersion")),
        build: string(field(value, "asbBuild")),
        build_at_ms: number(field(value, "asbBuildAtMs")),
    };
    for case in list(field(&values, "newer")) {
        let [other, own, wanted] = list(case) else { panic!("no case") };
        assert_eq!(newer_asb(&version(other), &version(own)), is_true(wanted), "{}", text_of(case));
    }
    for case in list(field(&values, "kinds")) {
        let [root, env, kind, refusal] = list(case) else { panic!("no case") };
        let got = match install_kind(&string(root), &env_of(env)) {
            Ok(kind) => (kind.name(), ""),
            Err(refusal) => ("", refusal),
        };
        assert_eq!(got, (&*string(kind), &*string(refusal)), "{}", text_of(case));
    }
}

fn env_of(value: &Lossless) -> Env {
    let Lossless::Object(entries) = value else { panic!("no environment") };
    entries.iter().map(|(name, value)| (name.to_string_lossy(), string(value))).collect()
}

fn env_json(env: &Env) -> String {
    let entries = env.iter().map(|(name, value)| (units(name), text(value)));
    text_of(&Lossless::Object(entries.collect()))
}

/// The first difference of the parts of one step.
fn assert_step(place: &str, step: &Lossless, got: &[Lossless], wanted: &[Lossless]) {
    for (index, (got, wanted)) in got.iter().zip(wanted).enumerate() {
        let (got, wanted) = (text_of(got), text_of(wanted));
        assert!(got == wanted, "{place}, part {index}, step {}\n  got    {got}\n  wanted {wanted}", text_of(step));
    }
    assert_eq!(got.len(), wanted.len());
}

/// Runs a test of each life, some at the same time.
async fn each_life<F: Future<Output = ()> + 'static>(lives: Vec<Lossless>, run: fn(usize, Lossless) -> F) {
    let mut left = lives.into_iter().enumerate();
    let mut running = tokio::task::JoinSet::new();
    loop {
        while running.len() < AT_ONCE
            && let Some((index, life)) = left.next()
        {
            running.spawn_local(run(index, life));
        }
        match running.join_next().await {
            Some(result) => result.unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic())),
            None => return,
        }
    }
}

fn lives_of(table: &str) -> Vec<Lossless> {
    list(field(&values(), table)).to_vec()
}

fn uuid(number: u32) -> String {
    format!("{number:08}-e89b-42d3-a456-42661417400f")
}

/// What the parts around a supervisor answer now, and what they saw in this step.
struct Around {
    seen: RefCell<Vec<Lossless>>,
    bind: RefCell<Lossless>,
    answers: RefCell<Lossless>,
    outbox: RefCell<String>,
    peers: RefCell<Lossless>,
    /// The members that gave their list since the last start.
    listed: RefCell<HashSet<String>>,
}

impl Around {
    fn saw(&self, parts: impl IntoIterator<Item = Lossless>) {
        self.seen.borrow_mut().push(Lossless::Array(parts.into_iter().collect()));
    }

    fn request(&self, call: &PeerCall) -> Result<ClientReply, ClientError> {
        let machine_id = machine_of(call);
        if call.path == "/peer/v1/peers" {
            if !self.listed.borrow_mut().insert(machine_id.to_owned()) {
                return Err(lost(false));
            }
            let body = read(field(&self.peers.borrow(), machine_id));
            return Ok(ClientReply { status: 200, etag: String::new(), body, address: String::new() });
        }
        let Some(asb_engine::group::PeerBody::Json(body)) = &call.body else { panic!("no body") };
        self.saw([
            text("request"),
            text(machine_id),
            text(call.method),
            text(&call.path),
            Lossless::Number(call.timeout.as_millis() as f64),
            text(&call.last_address),
            text(&text_of(body)),
        ]);
        let kind = match &*call.path {
            "/peer/v2/resolve-session" => "resolve",
            "/peer/v2/deliver" => "deliver",
            "/peer/v1/deliver" => "v1",
            other => panic!("{other}"),
        };
        let answers = self.answers.borrow();
        let answer = field(&answers, kind);
        if let Some(handed_off) = answer.get("error") {
            return Err(lost(is_true(handed_off)));
        }
        let message_id = body.get("message").and_then(|message| message.get("msgId")).map(string);
        let body = string(field(answer, "body")).replace("$msgId", &message_id.unwrap_or_default());
        Ok(ClientReply {
            status: number(field(answer, "status")) as u16,
            etag: String::new(),
            body: read_json(&body),
            address: "10.0.0.9".into(),
        })
    }

    fn bind(&self, request: &BindRequest, now: i64) -> Result<Binding, &'static str> {
        let (message_id, wake) = match request.wake {
            Wake::IfPossible => ("uuid", text("ready")),
            Wake::WithinMs(ms) => (&*request.message_id, Lossless::Number(ms as f64)),
        };
        let remaining = Lossless::Number(request.remaining_ms as f64);
        self.saw([text("bind"), text(&request.reference), text(message_id), remaining, wake]);
        let bind = self.bind.borrow();
        if let Some(code) = bind.get("code") {
            let code = string(code);
            return Err(if code == "throw" { "" } else { code.leak() });
        }
        Ok(Binding {
            runtime_session_id: uuid(5),
            host_session_id: bind.get("hostSessionId").map(string),
            ..binding(&request.message_id, now + number(field(&bind, "lifeMs")))
        })
    }
}

fn states_of(members: &[Lossless]) -> Vec<PollerState> {
    let state = |state: &Lossless| {
        let [machine_id, is_online, last_address] = list(state) else { panic!("no member") };
        let machine_id = string(machine_id);
        let name = if machine_id == B { "beta" } else { "gamma 😀" };
        PollerState { is_online: is_true(is_online), last_address: string(last_address), ..member(&machine_id, name) }
    };
    members.iter().map(state).collect()
}

fn reply_json(reply: PeerReply) -> Lossless {
    object([("status", Lossless::Number(reply.status.into())), ("body", reply.body)])
}

fn outcome_json(outcome: Outcome) -> Lossless {
    let reason = outcome.reason().map(|reason| ("reason", text(reason)));
    object([("outcome", text(outcome.name()))].into_iter().chain(reason))
}

/// One made-up machine with its supervisor.
struct Life {
    world: World,
    around: Rc<Around>,
    server: FakeRelay,
    relay: RelaySupervisor,
}

impl Life {
    async fn new(peers: &Lossless) -> Self {
        let world = World::new(&[]);
        let server = FakeRelay::new(&[("*", 200, json!({ "outcome": "submitted" }))]).await;
        let around = Rc::new(Around {
            seen: RefCell::default(),
            bind: RefCell::new(json!({ "lifeMs": 10_000 }).into()),
            answers: RefCell::new(Lossless::Null),
            outbox: RefCell::new("ok".into()),
            peers: RefCell::new(peers.clone()),
            listed: RefCell::default(),
        });
        world.group.members.replace(states_of(list(&json!([[B, true, "10.0.0.2"], [C, true, ""]]).into())));
        let own = around.clone();
        world.client.answers(move |call| own.request(call));
        let (own, clock) = (around.clone(), world.clock.clone());
        world.binder.answers(move |request| own.bind(request, clock.load(Ordering::Relaxed)));
        let (writes, logs, port) = (around.clone(), around.clone(), server.port);
        let options = RelayOptions {
            log: Box::new(move |line| logs.saw([text("log"), text(line)])),
            write_receipt: Some(Box::new(move |inbox, request, config_dir| {
                let inbox = inbox.map_or(Lossless::Null, |inbox| text(&inbox));
                let request = text(&text_of(&request));
                // The time limit is a constant of the usual writer.
                writes.saw([text("outbox"), inbox, request, Lossless::Number(2000.0), text(&config_dir)]);
                let result = match &**writes.outbox.borrow() {
                    "ok" => Ok(()),
                    outbox => Err(OutboxError { message: "x".into(), is_unsent: outbox == "unsent" }),
                };
                ready(result)
            })),
            first_line_ms: 10_000,
            stop_ms: 5_000,
            ..world.options(move |_| ChildPlan::port(port))
        };
        Self { world, around, server, relay: RelaySupervisor::new(options) }
    }

    async fn start(&self) {
        self.around.listed.borrow_mut().clear();
        self.relay.start().await;
        // The member lists come at once.
        settle().await;
    }

    /// The result of a step as JSON.
    async fn step(&self, step: &Lossless) -> Lossless {
        let relay = &self.relay;
        let value = |name: &str| read(field(step, name));
        let text_field = |name: &str| string(field(step, name));
        let identity = || identity_of(&text_field("machineId"), &field(step, "target").to_value());
        match &*text_field("do") {
            "deliver" => reply_json(relay.peer_deliver(value("value"), &text_field("caller")).await),
            "resolve" => reply_json(relay.peer_resolve_exact(value("value")).await),
            "deliverExact" => reply_json(relay.peer_deliver_exact(value("value"), &text_field("caller")).await),
            "open" => {
                let Lossless::String(name) = field(step, "name") else { panic!("no name") };
                let name = if name.is_well_formed() { units(&expand(&name.to_string_lossy())) } else { name.clone() };
                let session_ids = list(field(step, "sessionIds")).iter().map(string).collect();
                Lossless::Bool(relay.open_on_demand(OnDemandSession { identity: identity(), session_ids, name }).await)
            }
            "send" => reply_json(relay.send(value("value")).await),
            "exact" => {
                let return_to = ReturnTarget {
                    runtime_session_id: uuid(9),
                    proc_start: "42".into(),
                    ..return_to(number(field(step, "pid")) as u32)
                };
                let send = ExactSend {
                    identity: identity(),
                    sender: value("sender"),
                    message: value("message"),
                    remaining_ms: number(field(step, "remainingMs")),
                    return_to,
                    receipt_reference: step.get("receiptReference").map(string),
                };
                outcome_json(relay.send_exact(send).await)
            }
            "sendReceipt" => {
                let around = self.around.clone();
                let on_drop =
                    move |id: &str, reason: &Units| around.saw([text("drop"), text(id), reason.clone().into()]);
                reply_json(relay.send_receipt(value("value"), on_drop).await)
            }
            "bound" => {
                let bound = Binding { runtime_session_id: uuid(5), ..binding(&uuid(1), 5) };
                let input = step.get("phoneInput").map(read);
                match relay.deliver_bound_phone(bound, value("sender"), value("message"), input).await {
                    Ok(outcome) => outcome_json(outcome),
                    Err(error) => object([
                        ("code", text(&error.code)),
                        ("message", text(&error.message)),
                        ("status", error.status.map_or(Lossless::Null, |status| Lossless::Number(status.into()))),
                    ]),
                }
            }
            kind => {
                self.change(kind, step).await;
                Lossless::Null
            }
        }
    }

    /// A step that only changes the parts around the supervisor.
    async fn change(&self, kind: &str, step: &Lossless) {
        let around = &self.around;
        match kind {
            "clock" => self.world.advance(number(field(step, "ms"))),
            "members" => drop(self.world.group.members.replace(states_of(list(field(step, "members"))))),
            "relay" => {
                let [status, body] = list(field(step, "answer")) else { panic!("no answer") };
                self.server.set_text("*", number(status) as u16, &string(body));
            }
            "bind" => drop(around.bind.replace(field(step, "bind").clone())),
            "answers" => drop(around.answers.replace(step.clone())),
            "outbox" => drop(around.outbox.replace(string(field(step, "outbox")))),
            "peers" => drop(around.peers.replace(field(step, "peers").clone())),
            "restart" => {
                self.relay.stop().await;
                self.start().await;
            }
            other => panic!("{other}"),
        }
    }
}

async fn supervisor_life(index: usize, life: Lossless) {
    let machine = Life::new(field(&life, "peers")).await;
    if is_true(field(&life, "runs")) {
        machine.start().await;
    }
    let mut last = String::new();
    for (number, (step, wanted)) in list(field(&life, "steps")).iter().zip(list(field(&life, "results"))).enumerate() {
        machine.around.seen.take();
        machine.server.calls.take();
        let result = machine.step(step).await;
        let remote = text_of(&machine.relay.remote_peers());
        // In one step, the relay gets its request after all the other ones.
        let mut seen = machine.around.seen.take();
        let call = |call: RelayCall| {
            let parts = [text("relay"), text(&call.method), text(&call.path), text(&call.body)];
            Lossless::Array(parts.to_vec())
        };
        seen.extend(machine.server.calls.take().into_iter().map(call));
        let has_list = matches!(&*string(field(step, "do")), "relay" | "restart");
        let peers =
            if has_list { text(&text_of(&reply_json(machine.relay.peer_peers().await))) } else { Lossless::Null };
        let status = machine.relay.status().to_json();
        let got = [
            text(&text_of(&result)),
            Lossless::Array(seen),
            if remote == last { Lossless::Null } else { text(&remote) },
            peers,
            field(&status, "state").clone(),
        ];
        assert_step(&format!("life {index}, step {number}"), step, &got, list(wanted));
        last = remote;
    }
    machine.relay.stop().await;
}

#[test]
fn whole_lives_of_a_supervisor_are_the_ones_of_the_baseline() {
    run(each_life(lives_of("supervisors"), supervisor_life));
}

/// `{ ...value }` as an object: 1.26.0 also writes a text or a list this way.
fn spread(value: Lossless) -> Lossless {
    let items = match value {
        Lossless::Object(_) => return value,
        Lossless::Array(items) => items,
        Lossless::String(text) => text.as_slice().iter().map(|unit| Units::from(vec![*unit]).into()).collect(),
        _ => vec![],
    };
    Lossless::Object(items.into_iter().enumerate().map(|(index, item)| (units(&index.to_string()), item)).collect())
}

/// `[path, mode, start of the hash]` of each file of the packages, in the order of their paths.
fn tree(directory: &str) -> Lossless {
    fn add(folder: &str, files: &mut Vec<String>) {
        for name in asb_core::folder::read_dir_sorted(folder).unwrap_or_default() {
            let file = format!("{folder}/{name}");
            if fs::metadata(&file).unwrap().is_dir() { add(&file, files) } else { files.push(file) }
        }
    }
    let mut files = Vec::new();
    add(directory, &mut files);
    let names = files.iter().map(|file| &file[directory.len() + 1..]);
    // The state files have their own check. 1.26.0 has no packed program.
    let is_shown = |name: &&str| {
        (name.contains('/') || !name.ends_with(".json")) && !name[40.min(name.len())..].starts_with("/program/")
    };
    let mut names: Vec<&str> = names.filter(is_shown).collect();
    names.sort_unstable();
    let entry = |name: &str| {
        let file = format!("{directory}/{name}");
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        json!([name, mode, sha256_hex(&fs::read(&file).unwrap())[..12]])
    };
    names.into_iter().map(entry).collect::<Value>().into()
}

async fn updater_step(updater: &Updater, update: &mut MachineUpdate, step: &Lossless, wanted: &[Lossless]) -> Lossless {
    let text_field = |name: &str| string(field(step, name));
    match &*text_field("do") {
        "start" => {
            updater.can_start.set(is_true(field(step, "starts")));
            let package = field(step, "package");
            let package = match package.get("error") {
                Some(Lossless::String(message)) => {
                    let status_code = number(field(package, "status")) as u16;
                    Err(GroupError { status_code, message: message.clone(), suggestion: None })
                }
                _ => Ok(read_json(&string(field(package, "value")))),
            };
            return match update.start(ready(package)).await {
                Ok(()) => text("started"),
                Err(error) => Lossless::Array(vec![Lossless::Number(error.status_code.into()), error.message.into()]),
            };
        }
        "exit" => {
            let code = field(step, "code");
            updater.exit((*code != Lossless::Null).then(|| number(code) as i32));
            // The state file changes a moment later.
            for _ in 0..400 {
                settle().await;
                if updater.file("state.json") == wanted[3] {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        "clock" => drop(updater.clock.fetch_add(number(field(step, "ms")), Ordering::Relaxed)),
        "tried" => return Lossless::Bool(update.tried(&text_field("build")).await),
        "mark" => {
            for build in list(field(step, "builds")) {
                update.mark_tried(&string(build)).await.unwrap();
            }
        }
        "refresh" => {
            let runs = Rc::new(Cell::new(0));
            let count = runs.clone();
            let refresh = async move {
                count.set(1);
                Ok(())
            };
            update.refresh_bridge(refresh).await.unwrap();
            return Lossless::Number(runs.get().into());
        }
        "updated" => {
            let own = AsbVersion { build: text_field("build"), ..updater.asb.clone() };
            *update = MachineUpdate::new(updater.options(own));
            updater.exits.take();
        }
        "result" => write_update_state(&updater.directory, &spread(read_json(&text_field("state")))).unwrap(),
        "file" => {
            asb_core::safe_file::create_private_dir(&updater.directory).unwrap();
            let file = format!("{}/{}", updater.directory, text_field("name"));
            fs::write(&file, text_field("text")).unwrap();
            set_mode(&file, 0o600).unwrap();
        }
        other => panic!("{other}"),
    }
    Lossless::Null
}

async fn updater_life(index: usize, life: Lossless) {
    let own = field(&life, "own");
    let asb = AsbVersion {
        version: string(field(own, "asbVersion")),
        build: string(field(own, "asbBuild")),
        build_at_ms: number(field(own, "asbBuildAtMs")),
    };
    let updater = Updater::new(asb.clone(), &string(field(&life, "root")), env_of(field(&life, "env")));
    let mut update = MachineUpdate::new(updater.options(asb));
    assert_eq!(update.refusal(), string(field(&life, "refusal")));
    for (number, (step, wanted)) in list(field(&life, "steps")).iter().zip(list(field(&life, "results"))).enumerate() {
        let mut wanted = list(wanted).to_vec();
        updater.logs.take();
        updater.started.take();
        let result = updater_step(&updater, &mut update, step, &wanted).await;
        let logs = updater.logs.take();
        let logs = logs.iter().map(|line| json!(["log", updater.shown(line)]));
        let started = updater.started.take();
        let started = started.iter().map(|command| {
            assert_eq!(command.args[0], "asb-update");
            json!(["start", updater.shown(&command.args[1]), env_json(&command.env)])
        });
        let seen: Value = started.chain(logs).collect();
        // A line of the log has no half emoji.
        wanted[1] = wanted[1].to_value().into();
        let got = [
            text(&text_of(&result)),
            seen.into(),
            text(&text_of(&update.state().await.to_json())),
            updater.file("state.json"),
            updater.file("history.json"),
            text(&sha256_hex(text_of(&tree(&updater.directory)).as_bytes())),
        ];
        assert_step(&format!("life {index}, step {number}"), step, &got, &wanted);
    }
}

#[test]
fn whole_lives_of_an_updater_are_the_ones_of_the_baseline() {
    run(each_life(lives_of("updates"), updater_life));
}

/// The package of the build `b` with these files too.
fn package_with(files: impl IntoIterator<Item = (String, Lossless)>) -> Lossless {
    let base64 = |bytes: &[u8]| text(&base64::Engine::encode(&base64::prelude::BASE64_STANDARD, bytes));
    let start = [("package.json", ""), ("src/build.txt", &build("b")), ("scripts/asb-package.mjs", "")];
    let start = start.map(|(path, bytes)| (path.to_owned(), base64(bytes.as_bytes())));
    let programs = programs("linux-x64", b"program").map(|(path, bytes)| (path, base64(&bytes)));
    let files = start.into_iter().chain(programs).chain(files);
    let files = files.map(|(path, data)| object([("path", text(&path)), ("data", data)])).collect();
    object([
        ("version", text("1.27.0")),
        ("build", text(&build("b"))),
        ("builtAtMs", Lossless::Number(2000.0)),
        ("files", Lossless::Array(files)),
    ])
}

#[test]
fn the_files_of_odd_base64_texts_have_the_bytes_of_the_baseline() {
    run(async {
        let values = values();
        let cases = list(field(&values, "base64Texts"));
        let updater = Updater::user(asb("a", 1000));
        let files = cases.iter().enumerate().map(|(index, case)| (format!("src/{index}.mjs"), list(case)[0].clone()));
        updater.update().start(ready(Ok(package_with(files)))).await.unwrap();
        for (index, case) in cases.iter().enumerate() {
            let file = format!("{}/{}/package/src/{index}.mjs", updater.directory, build("b"));
            let bytes: String = fs::read(file).unwrap().iter().map(|byte| format!("{byte:02x}")).collect();
            assert_eq!(bytes, string(&list(case)[1]), "{}", text_of(case));
        }
    });
}

#[test]
fn a_damaged_list_of_the_tried_builds_gives_the_result_the_error_and_the_file_of_the_baseline() {
    run(async {
        for case in list(field(&values(), "histories")) {
            let [before, tried, error, after] = list(case) else { panic!("{}", text_of(case)) };
            let updater = Updater::user(asb("a", 1000));
            let update = updater.update();
            fs::create_dir(&updater.directory).unwrap();
            fs::write(format!("{}/history.json", updater.directory), string(before)).unwrap();
            // An error is a line in the log, and no update.
            let (is_tried, lines) = match tried {
                Lossless::String(error) => {
                    (true, vec![format!("ASB cannot update itself: {}", error.to_string_lossy())])
                }
                tried => (is_true(tried), vec![]),
            };
            assert_eq!((update.tried(&build("b")).await, updater.logs.take()), (is_tried, lines), "{}", text_of(case));
            let marked =
                update.mark_tried(&build("b")).await.err().map_or(Lossless::Null, |error| text(&error.message));
            assert_eq!((&marked, &updater.file("history.json")), (error, after), "{}", text_of(case));
        }
    });
}

#[test]
fn the_log_names_the_folder_of_a_package_that_asb_cannot_make() {
    // Root can write into each folder.
    if rustix::process::getuid().is_root() {
        return;
    }
    run(async {
        for case in list(field(&values(), "faults")) {
            let [fault, status, message, lines] = list(case) else { panic!("{}", text_of(case)) };
            let updater = Updater::user(asb("a", 1000));
            let folder = format!("{}/{}", updater.directory, build("b"));
            fs::create_dir(&updater.directory).unwrap();
            match &*string(fault) {
                "locked update folder" => set_mode(&updater.directory, 0o500).unwrap(),
                "locked build folder" => {
                    fs::create_dir(&folder).unwrap();
                    set_mode(&folder, 0o500).unwrap();
                }
                "link to nothing" => std::os::unix::fs::symlink("nothing", &folder).unwrap(),
                other => panic!("{other}"),
            }
            let error = updater.update().start(ready(Ok(package_with([])))).await.unwrap_err();
            set_mode(&updater.directory, 0o700).unwrap();
            let shown = updater.shown(&error.message.to_string_lossy());
            assert_eq!((i64::from(error.status_code), shown), (number(status), string(message)), "{}", text_of(case));
            let logs: Vec<String> = updater.logs.take().iter().map(|line| updater.shown(line)).collect();
            assert_eq!(logs, list(lines).iter().map(string).collect::<Vec<_>>());
        }
    });
}

#[test]
fn a_build_folder_with_other_rights_goes_away_as_far_as_in_the_baseline_and_with_its_errors() {
    // Root can write into each folder.
    if rustix::process::getuid().is_root() {
        return;
    }
    run(async {
        for case in list(field(&values(), "removals")) {
            let [place, mode, files, status, message, lines, left] = list(case) else { panic!("{}", text_of(case)) };
            let updater = Updater::user(asb("a", 1000));
            updater.can_start.set(false);
            let folder = format!("{}/{}", updater.directory, build("b"));
            let place = join(&[&folder, &string(place)]);
            fs::create_dir_all(&place).unwrap();
            for file in list(files) {
                let file = format!("{folder}/{}", string(file));
                fs::create_dir_all(asb_core::path::dirname(&file)).unwrap();
                fs::write(file, "old").unwrap();
            }
            set_mode(&place, number(mode) as u32).unwrap();
            let error = updater.update().start(ready(Ok(package_with([])))).await.unwrap_err();
            if fs::exists(&place).unwrap() {
                set_mode(&place, 0o700).unwrap();
            }
            let shown = updater.shown(&error.message.to_string_lossy());
            assert_eq!((i64::from(error.status_code), shown), (number(status), string(message)), "{}", text_of(case));
            let logs: Vec<String> = updater.logs.take().iter().map(|line| updater.shown(line)).collect();
            assert_eq!(logs, list(lines).iter().map(string).collect::<Vec<_>>(), "{}", text_of(case));
            let names = asb_core::folder::read_dir_recursive(&folder).ok().map(|mut names| {
                // 1.26.0 has no packed program.
                names.retain(|name| name.split('/').next() != Some("program"));
                names.sort_unstable();
                names
            });
            let wanted = if let Lossless::Array(left) = left { Some(left.iter().map(string).collect()) } else { None };
            assert_eq!(names, wanted, "{}", text_of(case));
        }
    });
}
