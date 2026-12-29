//! The tracker, the board sync, the store of phone requests, and the sounds against `fixtures/board-marks.json`, which `fixtures/make-board-marks.mjs` made
//! with the baseline.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Weak;
use std::sync::LazyLock;

use asb_core::agy::request::Decision;
use asb_core::js::Units;
use asb_core::requests::{
    PhoneDecision, RequestKind, answers_for, checked_approval, checked_decision, checked_questions,
};
use asb_engine::board_sync::{
    BoardBody, BoardReply, BoardSync, BoardSyncOptions, MemberCall, SyncGroup, SyncMark, SyncValue, wins,
};
use asb_engine::questions::{OpenRequest, RequestAnswer, RequestStore, SOCKET_GRACE};
use asb_engine::sounds::{InputChange, Sound, SoundMark, SoundWatcher, sound_baseline, sound_events};
use asb_engine::usage::LocalFuture;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, oneshot};

use super::*;

/// 2026-10-07T22:30:00Z
const START: i64 = 1_791_412_200_000;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-marks.json");
    let file = std::env::var("ASB_BOARD_MARKS").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

type Check = Result<(), String>;

/// Runs `check` for each case of a table, and fails with the first difference of some cases.
fn each(table: &str, check: impl Fn(&Value) -> Check) {
    let cases = list(&VALUES[table]);
    assert!(cases.len() > 2, "{table}");
    let failures: Vec<String> = cases
        .iter()
        .enumerate()
        .filter_map(|(index, case)| check(case).err().map(|error| format!("{index}: {error}")))
        .collect();
    let count = failures.len();
    assert!(failures.is_empty(), "{table}: {count} of {}\n{}", cases.len(), failures[..count.min(5)].join("\n"));
}

/// The text of the result of a step, which is a hash in the fixture when it is long.
fn same(place: impl std::fmt::Display, got: &str, wanted: &Value) -> Check {
    let wanted = str(wanted);
    let digest = || {
        let digest = Sha256::digest(got);
        format!("#{}", digest[..8].iter().map(|byte| format!("{byte:02x}")).collect::<String>())
    };
    if got == wanted || (wanted.starts_with('#') && digest() == wanted) {
        return Ok(());
    }
    let start = got.chars().zip(wanted.chars()).take_while(|(a, b)| a == b).count().saturating_sub(120);
    let part = |text: &str| text.chars().skip(start).take(500).collect::<String>();
    Err(format!("{place}\n  got    {}\n  wanted {}", part(got), part(wanted)))
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("{value}"))
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap_or_else(|| panic!("{value}"))
}

fn int(value: &Value) -> i64 {
    value.as_i64().unwrap_or_else(|| panic!("{value}"))
}

fn index(value: &Value) -> usize {
    int(value).try_into().unwrap()
}

fn is_on(value: &Value) -> bool {
    value.as_bool().unwrap()
}

fn strings(value: &Value) -> Vec<String> {
    list(value).iter().map(|item| str(item).to_owned()).collect()
}

fn until(is_on: &Value, end: &Value) -> Option<i64> {
    is_on.as_bool().unwrap().then(|| int(end))
}

fn failure(error: &HttpError) -> Value {
    json!([error.message, error.status_code, error.expose])
}

fn contents(file: &str) -> Value {
    fs::read_to_string(file).map_or(Value::Null, Value::String)
}

fn board_json(board: &Board) -> Value {
    let next = board.hidden.next_status_check_at_ms;
    let next = if next.is_finite() { js::number(next) } else { Value::Null };
    json!([board.threads, board.providers, board.pinned_order, board.persistent_unread, next])
}

fn members(value: &Value) -> Option<HashSet<String>> {
    (!value.is_null()).then(|| strings(value).into_iter().collect())
}

fn pin_move(body: &Value) -> PinMove<'_> {
    match (body["direction"].as_str(), body["placement"].as_str()) {
        (Some("up"), _) => PinMove::Up,
        (Some(_), _) => PinMove::Down,
        (_, Some("after")) => PinMove::After(str(&body["targetId"])),
        _ => PinMove::Before(str(&body["targetId"])),
    }
}

/// The action of a step on one row, and the reply of the baseline method.
async fn act(marks: &Marks, row: &mut Row, step: &[Value]) -> Result<Value, HttpError> {
    let now = marks.clock.now();
    let id = row.text(key::ID).to_owned();
    let mut reply = Value::Null;
    match str(&step[1]) {
        "read" => marks.mark(row, Mark::Read, now, now).await?,
        "unread" => marks.mark(row, Mark::Unread, now, now).await?,
        "drawer" => marks.drawer(row, until(&step[3], &step[4])).await?,
        "mute" => marks.mark(row, Mark::Mute { until_ms: ms(until(&step[3], &step[4])) }, now, now).await?,
        "discard" => marks.discard(row, is_on(&step[3]), is_on(&step[4])).await?,
        "pin" => reply = json!(marks.pin(&id, is_on(&step[3])).await?),
        "move" => reply = json!(marks.move_pin(&id, pin_move(&step[3])).await?),
        name => panic!("{name}"),
    }
    if !reply.is_null() {
        marks.apply(row, now as f64);
    }
    Ok(json!([reply, row]))
}

async fn tracker_list(steps: &Value) -> Check {
    let folder = temp();
    let file = at(&folder, "state/pending.json");
    let blocker = format!("{file}.{}.tmp", std::process::id());
    let mut marks = Marks::at(&file);
    let clock = marks.clock.clone();
    let mut board = Board::default();
    for (number, step) in list(steps).iter().enumerate() {
        let step = list(step);
        clock.set(int(&step[0]));
        let name = str(&step[1]);
        let reply = match name {
            "scan" => {
                board = board_of(int(&step[2]), list(&step[3]));
                if let Some(next) = step[4].as_f64() {
                    board.hidden.next_status_check_at_ms = next;
                }
                marks.observe(&mut board, members(&step[5]).as_ref()).await;
                board_json(&board)
            }
            "persistent" => {
                marks.persistent(is_on(&step[2]), &mut board).await;
                json!([board.threads, board.persistent_unread])
            }
            "apply" => {
                for row in &mut board.threads {
                    marks.apply(row, clock.now() as f64);
                }
                json!(board.threads)
            }
            "restart" | "file" => {
                if name == "file" {
                    fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
                    fs::write(&file, str(&step[2])).unwrap();
                }
                marks.tracker = PendingTracker::new(&*file, clock.clock());
                marks.load().await;
                Value::Null
            }
            "block" => {
                fs::create_dir_all(&blocker).unwrap();
                Value::Null
            }
            "unblock" => {
                fs::remove_dir(&blocker).unwrap();
                Value::Null
            }
            _ => {
                let row = &mut board.threads[index(&step[2])];
                act(&marks, row, step).await.unwrap_or_else(|error| failure(&error))
            }
        };
        let bad = contents(&format!("{file}.bad"));
        let got = json!([reply, marks.warning().unwrap_or(""), marks.write_count(), contents(&file), bad]);
        let place = format!("step {number} {}", js::stringify(&json!(step[..step.len() - 1])));
        same(place, &js::stringify(&got), &step[step.len() - 1])?;
    }
    Ok(())
}

#[test]
fn lists_of_tracker_steps_give_the_boards_and_files_of_the_baseline() {
    each("trackerLists", |steps| run(tracker_list(steps)));
}

#[test]
fn random_and_damaged_pending_files_load_as_in_the_baseline() {
    each("trackerLoads", |case| {
        run(async {
            let folder = temp();
            let file = at(&folder, "pending.json");
            fs::write(&file, str(&case[0])).unwrap();
            let marks = Marks::at(&file);
            marks.clock.set(START);
            let mut board = board_of(START, list(&case[1]));
            marks.observe(&mut board, Some(&HashSet::from([A.to_owned()]))).await;
            let got = json!([board_json(&board), contents(&file), contents(&format!("{file}.bad"))]);
            same(&case[0], &js::stringify(&got), &case[2])
        })
    });
}

/// A machine of the made-up group.
struct Machine {
    id: String,
    folder: String,
    skew: i64,
    is_on: Cell<bool>,
    is_in_group: Cell<bool>,
    is_lost: Cell<bool>,
    online: RefCell<Vec<String>>,
    marks: RefCell<Marks>,
    sync: RefCell<BoardSync>,
    board: RefCell<Board>,
}

struct World {
    clock: TestClock,
    machines: Vec<Machine>,
    members: RefCell<HashSet<String>>,
    events: Rc<RefCell<Vec<Lossless>>>,
    queue: Rc<Mutex<()>>,
}

fn values(items: impl IntoIterator<Item = Lossless>) -> Lossless {
    Lossless::Array(items.into_iter().collect())
}

fn json(value: Value) -> Lossless {
    Lossless::from(value)
}

fn reply_json(reply: &BoardReply) -> Lossless {
    let mut fields = json(json!({ "status": reply.status }));
    if let Lossless::Object(fields) = &mut fields {
        fields.insert("body".into(), reply.body.clone());
    }
    fields
}

struct TestGroup {
    world: Weak<World>,
    id: String,
}

impl TestGroup {
    fn with<T>(&self, read: impl FnOnce(&World, &Machine) -> T) -> T {
        let world = self.world.upgrade().unwrap();
        read(&world, world.machine(&self.id))
    }
}

impl SyncGroup for TestGroup {
    fn self_id(&self) -> String {
        self.with(|_, machine| if machine.is_in_group.get() { machine.id.clone() } else { String::new() })
    }

    fn member_ids(&self) -> HashSet<String> {
        self.with(
            |world, machine| {
                if machine.is_in_group.get() { world.members.borrow().clone() } else { HashSet::new() }
            },
        )
    }

    fn is_board_sync_on(&self) -> bool {
        self.with(|_, machine| machine.is_on.get())
    }

    fn online_members(&self) -> Vec<String> {
        self.with(|_, machine| machine.online.borrow().clone())
    }

    fn fetch_member(&self, machine_id: &str, path: &str, call: MemberCall) -> LocalFuture<Option<BoardReply>> {
        let world = self.world.upgrade().unwrap();
        let (id, target, path) = (self.id.clone(), machine_id.to_owned(), path.to_owned());
        Box::pin(async move {
            let queue = world.queue.clone();
            let _turn = queue.lock().await;
            let body = call.body.clone().unwrap_or(Lossless::Null);
            let event = [json(json!([id, target, path])), body, json(json!([call.timeout_ms, call.max_bytes]))];
            let [Lossless::Array(mut event), body, Lossless::Array(limits)] = event else { unreachable!() };
            event.push(body);
            event.extend(limits);
            world.events.borrow_mut().push(Lossless::Array(event));
            if world.machine(&id).is_lost.get() {
                return None;
            }
            let sync = world.machine(&target).sync.borrow().clone();
            let reply = match &call.body {
                Some(body) => sync.peer_push(body, &id).await,
                None => sync.peer_pull(path.split_once('=').unwrap().1.parse().unwrap()).await,
            };
            world.events.borrow_mut().push(values([json(json!(target)), reply_json(&reply)]));
            Some(reply)
        })
    }
}

impl World {
    fn new(machines: &Value, base: &TempDir) -> Rc<Self> {
        let ids: Vec<&str> = list(machines).iter().map(|machine| str(&machine[0])).collect();
        Rc::new_cyclic(|world| {
            let clock = TestClock::at(START);
            let events = Rc::default();
            let machine = |fields: &Value| {
                let (id, skew) = (str(&fields[0]), int(&fields[1]));
                let folder = at(base, id);
                let (marks, sync) = started(world, &clock, &events, id, &folder, skew);
                Machine {
                    id: id.to_owned(),
                    folder,
                    skew,
                    is_on: Cell::new(true),
                    is_in_group: Cell::new(true),
                    is_lost: Cell::new(false),
                    online: RefCell::new(ids.iter().filter(|other| **other != id).map(|id| (*id).to_owned()).collect()),
                    marks: RefCell::new(marks),
                    sync: RefCell::new(sync),
                    board: RefCell::default(),
                }
            };
            Self {
                machines: list(machines).iter().map(machine).collect(),
                members: RefCell::new(ids.iter().map(|id| (*id).to_owned()).collect()),
                queue: Rc::default(),
                clock: clock.clone(),
                events: events.clone(),
            }
        })
    }

    fn machine(&self, id: &str) -> &Machine {
        self.machines.iter().find(|machine| machine.id == id).unwrap()
    }

    fn restart(self: &Rc<Self>, machine: &Machine) {
        let world = Rc::downgrade(self);
        let (marks, sync) = started(&world, &self.clock, &self.events, &machine.id, &machine.folder, machine.skew);
        machine.marks.replace(marks);
        machine.sync.replace(sync);
        machine.board.take();
    }
}

/// The tracker and the sync of a machine that starts.
fn started(
    world: &Weak<World>,
    clock: &TestClock,
    events: &Rc<RefCell<Vec<Lossless>>>,
    id: &str,
    folder: &str,
    skew: i64,
) -> (Marks, BoardSync) {
    let tracker = PendingTracker::new(format!("{folder}/pending.json"), clock.clock());
    let event = |line: Option<&'static str>| {
        let (events, id) = (events.clone(), id.to_owned());
        move |text: &str| events.borrow_mut().push(json(json!([id, line.unwrap_or(text)])))
    };
    let (change, log) = (event(Some("change")), event(None));
    let sync = BoardSync::new(BoardSyncOptions {
        file: format!("{folder}/board-sync.json"),
        tracker: tracker.clone(),
        group: Rc::new(TestGroup { world: world.clone(), id: id.to_owned() }),
        now: clock.with_skew(skew),
        on_change: Box::new(move || change("")),
        log: Box::new(log),
    });
    (Marks { tracker, clock: clock.clone() }, sync)
}

/// An action on a machine, then its record.
async fn sync_act(machine: &Machine, step: &[Value], at_ms: i64) -> Result<bool, HttpError> {
    let marks = machine.marks.borrow().clone();
    let mut board = machine.board.take();
    let row = &mut board.threads[index(&step[3])];
    let id = row.text(key::ID).to_owned();
    let is_on = is_on(&step[5]);
    let until = is_on.then(|| int(&step[6]));
    let until_ms = until.unwrap_or_default() as f64;
    let muted_at_ms = if is_on { at_ms as f64 } else { 0.0 };
    let acted = match str(&step[4]) {
        "pin" => marks.pin(&id, is_on).await.map(|_| Some(SyncMark::Pin { is_pinned: is_on })),
        "move" => {
            let place = if is_on { PinMove::Up } else { PinMove::Down };
            marks.move_pin(&id, place).await.map(|_| None)
        }
        "read" => {
            marks.read(&id).await;
            Ok(Some(SyncMark::Read { is_unread: false }))
        }
        "unread" => {
            marks.unread(&id).await;
            Ok(Some(SyncMark::Read { is_unread: true }))
        }
        "drawer" => {
            let acted = marks.drawer_at(row, until, at_ms).await;
            acted.map(|()| Some(SyncMark::Drawer { is_in: is_on, until_ms }))
        }
        _ => {
            marks.mute(row, until, at_ms).await;
            Ok(Some(SyncMark::Mute { is_on, until_ms, muted_at_ms }))
        }
    };
    machine.board.replace(board);
    let mark = acted?;
    let has_order = matches!(mark, None | Some(SyncMark::Pin { .. }));
    let sync = machine.sync.borrow().clone();
    let stored = sync.record(&id, mark, has_order).await;
    let is_stored = stored.is_some();
    if let Some(pushed) = stored {
        pushed.await.unwrap();
    }
    Ok(is_stored)
}

async fn sync_list(case: &Value) -> Check {
    let base = temp();
    let world = World::new(&case[0], &base);
    for (number, step) in list(&case[1]).iter().enumerate() {
        let step = list(step);
        world.clock.set(int(&step[0]));
        world.events.borrow_mut().clear();
        let name = str(&step[1]);
        let reply = if name == "members" {
            world.members.replace(strings(&step[2]).into_iter().collect());
            Lossless::Null
        } else {
            let machine = &world.machines[index(&step[2])];
            let sync = machine.sync.borrow().clone();
            let marks = machine.marks.borrow().clone();
            let at_ms = world.clock.now() + machine.skew;
            match name {
                "scan" => {
                    let mut board = board_of(at_ms, list(&step[3]));
                    let members = world.members.borrow().clone();
                    marks.observe(&mut board, Some(&members)).await;
                    let has_applied = sync.scan(&mut board).await;
                    for row in &mut board.threads {
                        marks.apply(row, at_ms as f64);
                    }
                    let reply = json!([has_applied, board.threads, marks.pinned_order()]);
                    machine.board.replace(board);
                    json(reply)
                }
                "act" => json(sync_act(machine, step, at_ms).await.map_or_else(|error| failure(&error), Value::from)),
                "pull" => {
                    sync.pull(str(&step[3])).await;
                    Lossless::Null
                }
                "push" => reply_json(&sync.peer_push(&lossless(str(&step[3])), str(&step[4])).await),
                "since" => reply_json(&sync.peer_pull(step[3].as_f64().unwrap()).await),
                "lost" => {
                    machine.is_lost.set(is_on(&step[3]));
                    Lossless::Null
                }
                "online" => {
                    machine.online.replace(strings(&step[3]));
                    Lossless::Null
                }
                "switch" => {
                    machine.is_on.set(is_on(&step[3]));
                    if is_on(&step[3]) {
                        // In 1.26.0, a second use during the first read of the file works with an empty state.
                        sync.scan(&mut Board::default()).await;
                        sync.resume().await;
                    }
                    json(json!(sync.is_active()))
                }
                "group" => {
                    machine.is_in_group.set(is_on(&step[3]));
                    Lossless::Null
                }
                _ => {
                    if name == "file" {
                        fs::create_dir_all(&machine.folder).unwrap();
                        fs::write(format!("{}/board-sync.json", machine.folder), str(&step[3])).unwrap();
                    }
                    world.restart(machine);
                    Lossless::Null
                }
            }
        };
        let file = |machine: &Machine, name: &str| contents(&format!("{}/{name}", machine.folder));
        let state = |machine: &Machine| json!([file(machine, "pending.json"), file(machine, "board-sync.json")]);
        let states = world.machines.iter().map(state).collect::<Value>();
        let mut events = world.events.borrow().clone();
        if name == "switch" {
            // A resume pulls from all members at once: the order of its events comes from the file system.
            events.sort_by_cached_key(js::stringify_lossless);
        }
        let got = values([reply, Lossless::Array(events), json(states)]);
        let place = format!("step {number} {}", js::stringify(&json!(step[..step.len() - 1])));
        same(place, &js::stringify_lossless(&got), &step[step.len() - 1])?;
    }
    Ok(())
}

#[test]
fn lists_of_steps_in_a_group_give_the_replies_and_files_of_the_baseline() {
    each("syncLists", |case| run(sync_list(case)));
}

#[test]
fn the_origin_of_two_values_of_one_time_decides_as_in_the_baseline() {
    each("origins", |case| {
        let value =
            |is_on: bool, origin: &Value| SyncValue(json(json!({ "value": is_on, "atMs": 5, "origin": origin })));
        let is_newer = wins(&value(false, &case[0]), Some(&value(true, &case[1])));
        if json!(is_newer) == case[2] { Ok(()) } else { Err(format!("{is_newer} {case}")) }
    });
}

#[test]
fn board_bodies_are_checked_as_in_the_baseline() {
    each("bodies", |case| {
        let is_valid = BoardBody::of(&lossless(str(&case[0])), is_on(&case[1])).is_some();
        if json!(is_valid) == case[2] { Ok(()) } else { Err(format!("{is_valid} {case}")) }
    });
}

/// Replaces `@<unit>*<count>` with the long text.
fn long(value: Lossless) -> Lossless {
    let text = |units: Units| {
        let (first, text) = (units.slice(0, Some(1)), units.to_string_lossy());
        let Some((_, count)) = text.rsplit_once('*').filter(|_| first == Units::from("@")) else { return units };
        let unit = units.slice(1, Some(-1 - count.len().cast_signed()));
        // `Units` has no `repeat`: the JSON text has one.
        let unit = js::stringify_lossless(&Lossless::String(unit));
        let long = unit[1..unit.len() - 1].repeat(count.parse().unwrap());
        let Lossless::String(units) = lossless(&format!("\"{long}\"")) else { unreachable!() };
        units
    };
    match value {
        Lossless::String(units) => Lossless::String(text(units)),
        Lossless::Array(items) => Lossless::Array(items.into_iter().map(long).collect()),
        Lossless::Object(fields) => {
            Lossless::Object(fields.into_iter().map(|(name, value)| (name, long(value))).collect())
        }
        value => value,
    }
}

#[test]
fn the_checks_of_requests_give_the_values_of_the_baseline() {
    each("checks", |case| {
        let input = |index: usize| long(lossless(str(&case[index])));
        let got = match str(&case[0]) {
            "questions" => checked_questions(&input(1))
                .map(|questions| values(questions.iter().map(|question| question.to_json()))),
            "approval" => checked_approval(&input(1)).map(|approval| approval.to_json()),
            "decision" => {
                let approval = checked_approval(&input(1)).unwrap();
                checked_decision(&approval, &input(2)).map(|decision| decision.to_json())
            }
            _ => {
                let questions = checked_questions(&input(1)).unwrap();
                answers_for(&questions, &input(2)).map(|answers| answers.to_json())
            }
        };
        let got = js::stringify_lossless(&got.unwrap_or(Lossless::Null));
        same(js::stringify(case), &got, &case[case.as_array().unwrap().len() - 1])
    });
}

fn kind_of(value: &Value) -> Option<RequestKind> {
    match value.as_str()? {
        "question" => Some(RequestKind::Question),
        _ => Some(RequestKind::Approval),
    }
}

async fn store_list(steps: &Value) -> Check {
    let start = tokio::time::Instant::now();
    let now: Clock = Arc::new(move || START + i64::try_from(start.elapsed().as_millis()).unwrap());
    let store = RequestStore::new(now, SOCKET_GRACE);
    let events: Rc<RefCell<Vec<Lossless>>> = Rc::default();
    let listen = || {
        let events = events.clone();
        store.on_change(move || events.borrow_mut().push(json(json!("changed"))))
    };
    let mut listener = Some(listen());
    // The requests have the numbers of their opens.
    let mut ids: Vec<String> = Vec::new();
    let mut held: Vec<oneshot::Sender<()>> = Vec::new();
    for (number, step) in list(steps).iter().enumerate() {
        let step = list(step);
        events.borrow_mut().clear();
        let id = |value: &Value| {
            value.as_i64().and_then(|number| ids.get(usize::try_from(number).ok()?)).cloned().unwrap_or_default()
        };
        let number_of = |request: &OpenRequest| ids.iter().position(|id| *id == request.request_id);
        let view = |request: &OpenRequest| {
            let kind = request.kind().name();
            json!([
                number_of(request),
                request.provider,
                request.session_key,
                kind,
                request.created_at_ms,
                request.is_on_screen()
            ])
        };
        let set = |value: &Value| strings(value);
        let name = str(&step[0]);
        let mut opened = None;
        let mut waiting = None;
        let reply = match name {
            "open" => {
                let request = &step[1];
                let part = |name: &str| request.get(name).map(|value| Lossless::from(value.clone()));
                let (questions, approval) = (part("questions"), part("approval"));
                let (provider, session) = (str(&request["provider"]), str(&request["sessionKey"]));
                match store.open(provider, session, questions.as_ref(), approval.as_ref()) {
                    Ok(request_id) => {
                        opened = Some(request_id);
                        json!(ids.len())
                    }
                    Err(error) => failure(&error),
                }
            }
            "wait" => {
                let (left, gone) = oneshot::channel::<()>();
                let reply = store.wait(&id(&step[1]), int(&step[2]), async move {
                    let _ = gone.await;
                });
                waiting = Some(left);
                let is_known = reply.is_some();
                if let Some(reply) = reply {
                    let (events, number) = (events.clone(), held.len());
                    tokio::task::spawn_local(async move {
                        let reply = reply.await.to_json();
                        events.borrow_mut().push(values([json(json!(number)), reply]));
                    });
                }
                json!(is_known)
            }
            "gone" => {
                if index(&step[1]) < held.len() {
                    let (left, _) = oneshot::channel();
                    let _ = std::mem::replace(&mut held[index(&step[1])], left).send(());
                }
                Value::Null
            }
            "move" => {
                sleep_ms(int(&step[1])).await;
                Value::Null
            }
            "answer" => {
                let answer = match kind_of(&step[2]) {
                    Some(RequestKind::Question) => {
                        let questions = lossless(r#"[{"question":"Go?","options":[{"label":"Yes"}]}]"#);
                        let questions = checked_questions(&questions).unwrap();
                        RequestAnswer::Answers(answers_for(&questions, &lossless(r#"[{"selected":["Yes"]}]"#)).unwrap())
                    }
                    _ => RequestAnswer::Decision(PhoneDecision { decision: Decision::Deny, note: None }),
                };
                json!(store.answer(&id(&step[1]), answer))
            }
            "close" => {
                store.close(&id(&step[1]));
                Value::Null
            }
            "closeAll" => {
                store.close_all(kind_of(&step[1]));
                Value::Null
            }
            "screen" => json!(store.set_on_screen(&id(&step[1]), is_on(&step[2]))),
            "session" => {
                let found = store.for_session(str(&step[1]), str(&step[2]), kind_of(&step[3]));
                found.map_or(Value::Null, |request| view(&request))
            }
            "replaced" => json!(store.was_replaced(&id(&step[1]))),
            "list" => {
                let open: Vec<Value> = store.open_requests().iter().map(|request| view(request)).collect();
                json!([open, store.has_requests()])
            }
            "canOpen" => json!(store.can_open(str(&step[1]), str(&step[2]))),
            "reconcile" => {
                let (pending, unknown) = (set(&step[3]), set(&step[4]));
                let texts = |ids: &'_ [String]| ids.iter().map(String::as_str).collect::<HashSet<&str>>().len();
                assert!(texts(&pending) <= 3 && texts(&unknown) <= 3);
                store.reconcile(
                    str(&step[1]),
                    kind_of(&step[2]).unwrap(),
                    &pending.iter().map(String::as_str).collect(),
                    &unknown.iter().map(String::as_str).collect(),
                );
                Value::Null
            }
            "sweep" => {
                store.sweep();
                Value::Null
            }
            _ => {
                listener = is_on(&step[1]).then(&listen);
                Value::Null
            }
        };
        ids.extend(opened);
        held.extend(waiting);
        settle().await;
        let got = values([json(reply), Lossless::Array(events.borrow().clone())]);
        let place = format!("step {number} {}", js::stringify(&json!(step)));
        same(place, &js::stringify_lossless(&got), &step[step.len() - 1])?;
    }
    drop(listener);
    Ok(())
}

#[test]
fn lists_of_calls_of_the_request_store_give_the_replies_of_the_baseline() {
    each("storeLists", |steps| run(store_list(steps)));
}

fn sound_json(sound: Sound) -> [Value; 2] {
    match sound {
        Sound::Done => [json!(1), Value::Null],
        Sound::Failed => [json!(2), Value::Null],
        Sound::Input(InputChange::Approval) => [json!(4), json!("approval")],
        Sound::Input(InputChange::Question) => [json!(4), json!("question")],
        Sound::Input(InputChange::Both) => [json!(4), json!("both")],
    }
}

fn mark_json(id: &str, mark: &SoundMark) -> Value {
    let bit = |is_set: bool, bit: u8| if is_set { bit } else { 0 };
    let bits = bit(mark.is_done, 1) | bit(mark.is_failed, 2) | bit(mark.has_question || mark.has_action, 4);
    let time = |at_ms: Option<f64>| at_ms.map_or(Value::Null, js::number);
    let times = [mark.question_at_ms, mark.action_at_ms, mark.asked_at_ms].map(time);
    json!([id, bits, mark.has_question, mark.has_action, times[0], times[1], times[2]])
}

#[test]
fn lists_of_boards_give_the_sounds_of_the_baseline() {
    each("soundLists", |steps| {
        let calls: Rc<RefCell<Vec<Value>>> = Rc::default();
        let can_play = Rc::new(Cell::new(true));
        let (played, switch) = (calls.clone(), can_play.clone());
        let mut watcher =
            SoundWatcher::new(move |sound| played.borrow_mut().push(json!(sound_json(sound))), move || switch.get());
        let mut baseline = None;
        for (number, step) in list(steps).iter().enumerate() {
            let rows = rows(list(&step[0]));
            can_play.set(is_on(&step[2]));
            let events: Vec<Value> = sound_events(baseline.as_ref(), &rows)
                .into_iter()
                .map(|event| {
                    let [kind, change] = sound_json(event.sound);
                    json!([event.row_id, kind, change])
                })
                .collect();
            sound_baseline(baseline.get_or_insert_default(), &rows);
            watcher.update(&rows, is_on(&step[1]));
            let mut marks: Vec<_> = baseline.iter().flatten().map(|(id, mark)| (id, mark_json(id, mark))).collect();
            marks.sort_by_key(|(a, _)| *a);
            let marks: Vec<Value> = marks.into_iter().map(|(_, mark)| mark).collect();
            let got = js::stringify(&json!([events, marks, calls.take()]));
            same(format!("step {number} {}", js::stringify(step)), &got, &step[3])?;
        }
        Ok(())
    });
}
