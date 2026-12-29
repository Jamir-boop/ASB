//! The snapshot and the saved list against `fixtures/board-snapshot.json`, which `fixtures/make-board-snapshot.mjs` made with the baseline.

use std::collections::VecDeque;
use std::sync::LazyLock;

use asb_core::path::{self, dirname};
use asb_core::reader::{FileChange, FileScan, WatchState};
use asb_engine::snapshot::{EventFields, Opens, Raise};
use asb_engine::watchers::ReadWatchPaths;
use serde_json::Map;
use sha2::{Digest, Sha256};

use super::world::{Log, World, advance_time, next_timer, timers_of};
use super::*;

/// 2026-10-07T22:30:00Z
const START: i64 = 1_791_412_200_000;

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-snapshot.json");
    let file = std::env::var("ASB_BOARD_SNAPSHOT").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

/// The text of the result of a step, which is a hash in the fixture when it is long.
fn same(place: impl std::fmt::Display, got: &str, wanted: &Value) -> Result<(), String> {
    let wanted = wanted.as_str().unwrap();
    let digest = || {
        let digest = Sha256::digest(got);
        format!("#{}", digest[..8].iter().map(|byte| format!("{byte:02x}")).collect::<String>())
    };
    if got == wanted || (wanted.starts_with('#') && digest() == wanted) {
        return Ok(());
    }
    Err(format!("{place}\n  got    {got}\n  wanted {wanted}"))
}

fn check(table: &str, check: impl Fn(&Value) -> Result<(), String>) {
    let cases = VALUES[table].as_array().unwrap();
    assert!(cases.len() > 50, "{table}");
    let failures: Vec<String> = cases
        .iter()
        .enumerate()
        .filter_map(|(index, case)| check(case).err().map(|error| format!("{index}: {error}")))
        .collect();
    let count = failures.len();
    assert!(failures.is_empty(), "{table}: {count} of {}\n{}", cases.len(), failures[..count.min(5)].join("\n"));
}

const PROBES: [&str; 16] = [
    "/w",
    "/w/codex",
    "/w/codex/state_5.sqlite",
    "/w/codex/sessions",
    "/w/codex/sessions/a",
    "/w/codex/sessions/a/one.jsonl",
    "/w/codex/sessions/new",
    "/w/app",
    "/w/app/Cache",
    "/w/projects",
    "/w/projects/p/two.jsonl",
    "/w/late",
    "/w/late/x",
    "/w/pi",
    "data/codex",
    "data/codex/a",
];

/// The path, the source, `recursive`, and `optional`.
const SPECS: [(&str, Option<&str>, bool, bool); 9] = [
    ("/w/config", None, false, true),
    ("/w/codex", Some("codex"), false, false),
    ("/w/codex/sessions", Some("codex"), true, false),
    ("/w/app", Some("claude"), false, true),
    ("/w/projects", Some("claude"), true, false),
    ("/w/late", Some("claude"), true, true),
    ("/w/late", Some("codex"), false, false),
    ("/w/pi", Some("pi"), true, true),
    ("data/codex", Some("codex"), true, true),
];

type Held = Rc<RefCell<VecDeque<oneshot::Sender<bool>>>>;

/// Waits for a step that lets the first held scan or open end.
async fn hold(held: &Held) -> bool {
    let (sender, receiver) = oneshot::channel();
    held.borrow_mut().push_back(sender);
    receiver.await.unwrap_or(false)
}

fn release(held: &Held, is_good: &Value) {
    if let Some(sender) = held.borrow_mut().pop_front() {
        let _ = sender.send(*is_good == true);
    }
}

/// What the scans, the check of the sources, and the event fields give now.
struct Plan {
    specs: Vec<usize>,
    has_paths_fault: bool,
    has_fields_fault: bool,
    board: Value,
    mode: String,
    found: Value,
    loads: u32,
}

struct Model {
    log: Log,
    clock: TestClock,
    world: Rc<World>,
    plan: Rc<RefCell<Plan>>,
    snapshot: Snapshot,
    held: Held,
    /// The scans that no step holds.
    quick: Held,
    held_opens: Held,
    opens: Rc<Opens<Result<String, String>>>,
    readers: Cell<usize>,
    clients: RefCell<Vec<Option<Client>>>,
    server: Clients,
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("{value}"))
}

fn int(value: &Value) -> i64 {
    value.as_i64().unwrap_or_else(|| panic!("{value}"))
}

fn is_on(value: &Value) -> bool {
    value.as_bool().unwrap()
}

fn indexes(value: &Value) -> Vec<usize> {
    value.as_array().unwrap().iter().map(|item| item.as_u64().unwrap() as usize).collect()
}

/// The time of the board is the number of its load, because no part of the snapshot reads it.
fn number_of(board: &SharedBoard) -> f64 {
    board.borrow().generated_at_ms
}

impl Plan {
    fn board(&mut self) -> Board {
        self.loads += 1;
        let plan = &self.board;
        let mut board = board_of(&json!({ "threads": plan["rows"], "refreshIntervalMs": plan["interval"] }), 0);
        board.generated_at_ms = self.loads.into();
        board.hidden.next_status_check_at_ms = plan["next"].as_f64().unwrap_or(f64::INFINITY);
        board.hidden.local_refresh_interval_ms = plan["local"].as_u64().map(|interval| interval.try_into().unwrap());
        board
    }

    fn paths(&self) -> Vec<WatchedPath> {
        let path = |index: &usize| {
            let (path, source, recursive, optional) = SPECS[*index];
            let accepts = |name: &str, is_rename: bool| !name.contains("skip") && !(is_rename && name == "b");
            WatchedPath { path: path.to_owned(), source, recursive, optional, accepts: Rc::new(accepts) }
        };
        self.specs.iter().map(path).collect()
    }

    fn found(&self) -> Result<Vec<SourceHint>, LoadError> {
        let hint = |hint: &Value| SourceHint {
            source: if hint["source"] == "codex" { "codex" } else { "claude" },
            change: FileChange { file_path: str(&hint["filePath"]).to_owned(), index: is_on(&hint["index"]) },
        };
        let found = self.found.as_array().ok_or_else(|| LoadError::new("check"))?;
        Ok(found.iter().map(hint).collect())
    }
}

/// What a trusted scan answers for each path.
fn probes(watch: Option<WatchState>) -> String {
    let Some(watch) = watch else { return "full".to_owned() };
    let scan = FileScan::trusted(watch, Platform::Linux);
    let answer = |probe: &&str| {
        let is_without_index = |change: &FileChange| change.index;
        let unchanged = [scan.unchanged(probe), scan.unchanged_except(probe, is_without_index)];
        (u8::from(scan.can_reuse(probe)) + 2 * u8::from(unchanged[0]) + 4 * u8::from(unchanged[1])).to_string()
    };
    let resolved = path::resolve_here("data/codex/a").unwrap();
    PROBES.iter().chain([&&*resolved]).map(answer).collect()
}

impl Model {
    async fn new(setup: &Value) -> Self {
        let log = Log::default();
        let clock = TestClock::at(START);
        let world = Rc::new(World {
            log: log.clone(),
            is_native: is_on(&setup["native"]),
            inode: Cell::new(10),
            ..World::default()
        });
        setup["folders"].as_array().unwrap().iter().for_each(|folder| world.make(str(folder)));
        let plan = Rc::new(RefCell::new(Plan {
            specs: indexes(&setup["specs"]),
            has_paths_fault: false,
            has_fields_fault: false,
            board: setup["board"].clone(),
            mode: "now".to_owned(),
            found: json!([]),
            loads: 0,
        }));
        let (held, quick) = (Held::default(), Held::default());
        let add = {
            let log = log.clone();
            move |line: String| log.borrow_mut().push(line)
        };
        let load = {
            let (plan, held, quick, add) = (plan.clone(), held.clone(), quick.clone(), add.clone());
            move |scans: SourceScans| -> LocalFuture<Result<Board, LoadError>> {
                add(format!("load {} {}", probes(scans.codex), probes(scans.claude)));
                let (plan, held, quick) = (plan.clone(), held.clone(), quick.clone());
                Box::pin(async move {
                    let mode = plan.borrow().mode.clone();
                    let is_good = if mode == "held" { hold(&held).await } else { hold(&quick).await && mode == "now" };
                    if is_good { Ok(plan.borrow_mut().board()) } else { Err(LoadError::new("load")) }
                })
            }
        };
        let mut options = SnapshotOptions::new(&Env::new(), world.clone(), clock.clock(), Rc::new(load));
        let (change_log, check_log, check_plan) = (add.clone(), add.clone(), plan.clone());
        options.source_changed = Box::new(move |source, change| {
            let file = change.file_path.replacen(&path::current_dir().unwrap(), "<cwd>", 1);
            change_log(format!("changed {source} {file} {}", change.index));
        });
        options.check_sources = Rc::new(move |_| {
            check_log("check".to_owned());
            let found = check_plan.borrow().found();
            Box::pin(async { found })
        });
        let (paths_log, paths_plan) = (add.clone(), plan.clone());
        options.watch_paths = is_on(&setup["hasPaths"]).then(|| -> ReadWatchPaths {
            Rc::new(move || {
                paths_log("paths".to_owned());
                let plan = paths_plan.borrow();
                let paths = if plan.has_paths_fault { Err(LoadError::new("paths")) } else { Ok(plan.paths()) };
                Box::pin(async { paths })
            })
        });
        let shown: Rc<RefCell<Option<Snapshot>>> = Rc::default();
        let (fields_plan, fields_shown) = (plan.clone(), shown.clone());
        options.event_fields = is_on(&setup["fields"]).then(|| -> EventFields {
            Rc::new(move |_| {
                add("fields".to_owned());
                let (plan, shown) = (fields_plan.clone(), fields_shown.clone());
                Box::pin(async move {
                    yield_now().await;
                    let cached = shown.borrow().as_ref().and_then(Snapshot::cached);
                    let panel = js::number(cached.as_ref().map_or(0.0, number_of));
                    (!plan.borrow().has_fields_fault).then(|| Map::from_iter([("panel".to_owned(), panel)]))
                })
            })
        });
        options.platform = if setup["platform"] == "linux" { Platform::Linux } else { Platform::MacOs };
        options.debounce_ms = setup["debounce"].as_f64().unwrap();
        options.is_service = is_on(&setup["service"]);
        let snapshot = Snapshot::new(options);
        *shown.borrow_mut() = Some(snapshot.clone());
        Self {
            server: Clients::new(&snapshot, json!({ "uiClient": true })).await,
            log,
            clock,
            world,
            plan,
            snapshot,
            held,
            quick,
            held_opens: Held::default(),
            opens: Rc::default(),
            readers: Cell::default(),
            clients: RefCell::default(),
        }
    }

    fn add(&self, line: String) {
        self.log.borrow_mut().push(line);
    }

    /// A scan takes longer than everything else, so it ends only when nothing else goes on.
    async fn settle(&self) {
        settle().await;
        while !self.quick.borrow().is_empty() {
            release(&self.quick, &json!(true));
            settle().await;
        }
    }

    async fn time(&self, mut wait_ms: i64) {
        while let Some((left, kind)) = next_timer(&self.snapshot, wait_ms) {
            // The clock is right before the timer runs.
            self.clock.add(left);
            self.add(format!("timer {kind}"));
            advance_time(left).await;
            self.settle().await;
            wait_ms -= left;
        }
        advance_time(wait_ms).await;
        self.clock.add(wait_ms);
    }

    fn load(&self, force: bool) {
        let reader = self.readers.get() + 1;
        self.readers.set(reader);
        let (board, log) = (self.snapshot.load(force), self.log.clone());
        spawn_local(async move {
            let result = board.await.map_or_else(|error| error.message, |board| number_of(&board).to_string());
            log.borrow_mut().push(format!("reader {reader} {result}"));
        });
    }

    fn open(&self, fields: &Value, token: &str, via: Option<&str>) {
        let (log, held, opens) = (self.log.clone(), self.held_opens.clone(), self.opens.clone());
        let (row, token, via) = (row(fields), token.to_owned(), via.map(str::to_owned));
        spawn_local(async move {
            let (open_log, open_token) = (log.clone(), token.clone());
            let open = async move {
                open_log.borrow_mut().push(format!("open {open_token}"));
                if hold(&held).await { Ok(open_token) } else { Err(open_token) }
            };
            let result = opens.open_once(&row, via.as_deref(), open).await.unwrap();
            log.borrow_mut().push(format!("opened {token} {}", result.unwrap_or_else(|error| error)));
        });
    }

    async fn step(&self, name: &str, args: &[Value]) {
        let world = &self.world;
        let watch = || world.watches.borrow()[int(&args[0]) as usize].on_event.clone();
        let event = |kind: &Value, name: Option<String>| match str(kind) {
            "change" => WatchEvent::Change(name),
            "rename" => WatchEvent::Rename(name),
            _ => WatchEvent::Failed,
        };
        match name {
            "start" => self.snapshot.start(),
            "close" => self.snapshot.close(),
            "time" => self.time(int(&args[0])).await,
            "clock" => self.clock.add(int(&args[0])),
            "event" => watch()(event(&args[1], args[2].as_str().map(str::to_owned))),
            "burst" => (0..int(&args[2])).for_each(|file| watch()(event(&args[1], Some(format!("f{file}"))))),
            "make" => world.make(str(&args[0])),
            "remove" => world.remove(str(&args[0])),
            "replace" => {
                let inode = world.folders.borrow().contains_key(str(&args[0])).then(|| world.next_inode());
                inode.map(|inode| world.folders.borrow_mut().insert(str(&args[0]).to_owned(), inode));
            }
            "link" => {
                let mut links = world.links.borrow_mut();
                if !links.remove(str(&args[0])) {
                    links.insert(str(&args[0]).to_owned());
                }
            }
            "fault" => {
                let mut faults = world.faults.borrow_mut();
                match args[1].as_str() {
                    Some(code) => faults.insert(str(&args[0]).to_owned(), code.to_owned()),
                    None => faults.remove(str(&args[0])),
                };
            }
            "mode" => self.plan.borrow_mut().mode = str(&args[0]).to_owned(),
            "release" => release(&self.held, &args[0]),
            "board" => self.plan.borrow_mut().board = args[0].clone(),
            "found" => self.plan.borrow_mut().found = args[0].clone(),
            "specs" => self.plan.borrow_mut().specs = indexes(&args[0]),
            "pathsFault" => self.plan.borrow_mut().has_paths_fault = is_on(&args[0]),
            "watchFault" => world.has_watch_fault.set(is_on(&args[0])),
            "fieldsFault" => self.plan.borrow_mut().has_fields_fault = is_on(&args[0]),
            "load" => self.load(is_on(&args[0])),
            "row" => {
                if let Some(board) = self.snapshot.cached()
                    && let Some(row) = board.borrow_mut().threads.first_mut()
                {
                    row.set(key::TITLE, str(&args[0]));
                }
            }
            "invalidate" => {
                let change = Invalidation { hard: is_on(&args[1]), dirty: is_on(&args[2]) };
                self.snapshot.invalidate(str(&args[0]), change);
            }
            "text" => {
                let text = self.snapshot.cached().map(|board| self.snapshot.list_text(&board).to_string());
                self.add(text.unwrap_or_else(|| "no board".to_owned()));
            }
            "connect" => {
                let client = self.server.connect().await;
                self.clients.borrow_mut().push(Some(client));
            }
            "leave" => {
                let clients = self.snapshot.activity().clients;
                self.clients.borrow_mut()[int(&args[0]) as usize] = None;
                until("end of the client", || self.snapshot.activity().clients < clients).await;
            }
            "raise" => {
                let window = &args[0]["window"];
                let raise = match args[0]["app"].as_str() {
                    Some(app) => Raise::App(app.to_owned()),
                    None => Raise::Window {
                        pid: int(&window["pid"]).try_into().unwrap(),
                        title: window["title"].as_str().map(str::to_owned),
                    },
                };
                self.add(format!("raise {}", self.snapshot.raise(raise)));
            }
            "send" => self.snapshot.broadcast("sound", &args[0]),
            "openRow" => self.open(&args[0], str(&args[1]), args[2].as_str()),
            "releaseOpen" => release(&self.held_opens, &args[0]),
            _ => panic!("{name}"),
        }
    }

    async fn result(&self) -> Value {
        self.settle().await;
        let mut events = Vec::new();
        let clients = self.clients.take();
        for (index, client) in clients.iter().enumerate() {
            let Some(client) = client else { continue };
            events.extend(client.take(&self.snapshot).await.into_iter().map(|event| json!([index, event])));
        }
        self.clients.replace(clients);
        let cached = self.snapshot.cached();
        json!([self.log.take(), events, timers_of(&self.snapshot), js::number(cached.as_ref().map_or(0.0, number_of))])
    }
}

#[test]
fn random_steps_give_the_calls_the_events_and_the_timers_of_the_baseline() {
    check("runs", |case| {
        run(async {
            let model = Model::new(&case["setup"]).await;
            for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
                model.step(str(&step[0]), step[1].as_array().unwrap()).await;
                same(format!("step {index} {} {}", step[0], step[1]), &js::stringify(&model.result().await), &step[2])?;
            }
            Ok(())
        })
    });
}

/// The file, its mode, the mode of its folder, and the names in the folder.
fn contents(file: &str) -> [Value; 4] {
    use std::os::unix::fs::PermissionsExt as _;
    let code = |error: io::Error| Value::from(asb_core::process::error_code(&error));
    let mode = |path: &str| {
        let info = fs::symlink_metadata(path).map(|info| format!("{:o}", info.permissions().mode() & 0o7777));
        info.map_or_else(code, Value::from)
    };
    let names = asb_core::folder::read_dir_sorted(dirname(file)).map_or(Value::Null, Value::from);
    [fs::read_to_string(file).map_or_else(code, Value::from), mode(file), mode(dirname(file)), names]
}

#[test]
fn saved_lists_are_read_and_written_as_the_baseline_does() {
    use std::os::unix::fs::PermissionsExt as _;
    let set_mode = |path: &str, mode: &Value| {
        let mode = mode.as_u64().unwrap().try_into().unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    check("saved", |case| {
        let one = &case[0];
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("asb/last-list.json").to_str().unwrap().to_owned();
        if one["hasFolder"] == true {
            fs::create_dir(dirname(&file)).unwrap();
            if let Some(text) = one["text"].as_str() {
                fs::write(&file, text).unwrap();
                set_mode(&file, &one["mode"]);
            }
            set_mode(dirname(&file), &one["folderMode"]);
        }
        let results = run(async {
            let clock = TestClock::at(START);
            let is_open: Rc<Cell<bool>> = Rc::default();
            let load = {
                let (one, clock, is_open) = (one.clone(), clock.clone(), is_open.clone());
                move |_| -> LocalFuture<Result<Board, LoadError>> {
                    let (one, clock, is_open) = (one.clone(), clock.clone(), is_open.clone());
                    Box::pin(async move {
                        until("release", || is_open.get()).await;
                        let mut board = board_of(&one["board"], clock.now());
                        let interval = one["local"].as_u64().map(|interval| interval.try_into().unwrap());
                        board.hidden.local_refresh_interval_ms = interval;
                        Ok(board)
                    })
                }
            };
            let system = Rc::new(asb_engine::watchers::SystemWatch::default());
            let mut options = SnapshotOptions::new(&Env::new(), system, clock.clock(), Rc::new(load));
            options.is_service = is_on(&one["service"]);
            options.saved_list_file = file.clone();
            let (machine, revision) = (str(&one["machine"]).to_owned(), one["revision"].clone());
            options.machine_id = Rc::new(move || machine.clone());
            options.sources_revision = Rc::new(move || {
                let revision = revision.as_str().map(str::to_owned);
                Box::pin(async {
                    if revision.as_deref() == Some("error") { Err(LoadError::new("revision")) } else { Ok(revision) }
                })
            });
            let snapshot = Snapshot::new(options);
            snapshot.start();
            let stale = snapshot.stale_list().await;
            settle().await;
            clock.add(int(&one["wait"]));
            is_open.set(true);
            snapshot.load(false).await.unwrap();
            settle_files().await;
            let stale = stale.map(|list| json!([&*list.text, js::number(list.saved_at_ms)]));
            let later = snapshot.stale_list().await.map(|list| list.saved_at_ms);
            let results = [vec![json!(stale), json!(later)], contents(&file).to_vec()].concat();
            snapshot.close();
            results
        });
        if one["hasFolder"] == true {
            set_mode(dirname(&file), &json!(0o700));
        }
        let names =
            ["the stale list", "the stale list after the scan", "the file", "its mode", "the folder", "the names"];
        for (index, (name, got)) in names.iter().zip(results).enumerate() {
            same(format!("{name} of {one}"), &js::stringify(&got), &case[index + 1])?;
        }
        Ok(())
    });
}
