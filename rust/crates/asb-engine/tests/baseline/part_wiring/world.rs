//! A switchboard with made-up rows in place of the readers, behind its real server.

use asb_core::activity::messages::Machine;
use asb_engine::gateway::ReferenceScopes;
use asb_engine::wiring::LoadRows;

use super::*;
use crate::part_group::machine_peers::{self, exported};
use crate::part_group::{TestClient, TestTimers, id, pin, reply};
use crate::part_server::board_of;

/// The rows of the next scan.
pub type Rows = Rc<RefCell<Vec<Value>>>;

pub struct World {
    pub home: Home,
    pub clock: TestClock,
    pub logs: Rc<RefCell<Vec<String>>>,
    pub relay: Rc<TestRelay>,
    pub rows: Rows,
    pub requests: RequestStore,
    pub board: Switchboard,
    pub client: Client,
}

pub fn made_up(rows: &Rows, clock: &TestClock) -> LoadRows {
    let (rows, clock) = (rows.clone(), clock.clone());
    Rc::new(move || ready(Ok(board_of(&json!({ "threads": *rows.borrow() }), clock.now()))))
}

/// The board that the engine builds of these threads, in place of the rows.
pub fn built(threads: &Rows, clock: &TestClock) -> LoadRows {
    let (threads, clock) = (threads.clone(), clock.clone());
    let machine = || Machine { machine_id: id("a"), name: "desk".into() };
    Rc::new(move || ready(Ok(machine_peers::board_of(machine(), &threads.borrow(), clock.now()))))
}

/// All phone switches are on, and one phone is paired.
pub fn with_phone(home: &Home, options: &mut SwitchboardOptions) {
    super::phones(home, &NOW.into(), true);
    let (env, folder) = (home.env(), home.path().to_owned());
    options.devices = Rc::new(move || {
        let phone = Gateway::new(GatewayOptions::new(9, "1.26.0", "desk", env.clone(), &folder)).unwrap();
        Box::pin(async move { phone.devices().await })
    });
    options.answer_ready = Rc::new(|| true);
    options.approve_ready = Rc::new(|| true);
    options.message_ready = Rc::new(|| true);
    options.send_text_ready = Rc::new(|| true);
    options.claude.local.use_question_text(true);
}

/// The path of an action of this row.
pub fn route(row_id: &str, action: &str) -> String {
    format!("/api/threads/{}/{action}", row_id.replace(':', "%3A"))
}

impl World {
    /// The machine `a` with these rows.
    pub async fn new(rows: &[Value], change: impl FnOnce(&Home, &mut SwitchboardOptions)) -> Self {
        Self::in_home(Home::new(), rows, change).await
    }

    pub async fn in_home(home: Home, rows: &[Value], change: impl FnOnce(&Home, &mut SwitchboardOptions)) -> Self {
        let (clock, made_up_rows) = (TestClock::new(), Rows::new(RefCell::new(rows.to_vec())));
        let load_rows = made_up(&made_up_rows, &clock);
        Self::of(home, clock, made_up_rows, |home, options| {
            options.load_rows = Some(load_rows);
            change(home, options);
        })
        .await
    }

    /// The machine `a` with the board of these threads.
    pub async fn of_threads(
        home: Home,
        threads: &[Value],
        change: impl FnOnce(&Home, &mut SwitchboardOptions),
    ) -> Self {
        let (clock, threads) = (TestClock::new(), Rows::new(RefCell::new(threads.to_vec())));
        let load_rows = built(&threads, &clock);
        Self::of(home, clock, threads, |home, options| {
            options.load_rows = Some(load_rows);
            change(home, options);
        })
        .await
    }

    /// The machine `a` with these members and no own rows. All switches are on.
    pub async fn with_members(
        members: &[(&str, &str)],
        change: impl FnOnce(&Home, &mut SwitchboardOptions),
    ) -> (Self, Members) {
        let (home, clock) = (Home::new(), TestClock::new());
        let members = Members::new(&home, &clock, members);
        let (rows, group) = (Rows::default(), members.group());
        let load_rows = made_up(&rows, &clock);
        let world = Self::of(home, clock, rows, |home, options| {
            options.parts.group = group;
            options.load_rows = Some(load_rows);
            with_phone(home, options);
            change(home, options);
        })
        .await;
        (world, members)
    }

    /// The machine `a` with this home and the real readers.
    pub async fn of(
        home: Home,
        clock: TestClock,
        rows: Rows,
        change: impl FnOnce(&Home, &mut SwitchboardOptions),
    ) -> Self {
        let (logs, relay) = (Rc::<RefCell<Vec<String>>>::default(), TestRelay::new(&home));
        home.folder("<home>/proc", 0o755);
        let mut options = options_in(&home, &clock, &logs);
        options.machine = Rc::new(|| Machine { machine_id: id("a"), name: "desk".into() });
        options.reference_scopes = Rc::new(|| ReferenceScopes::new(b"made-up secret"));
        options.parts.relay = relay.clone();
        change(&home, &mut options);
        let requests = options.requests.clone();
        let board = Switchboard::new(options);
        let client = Client::of(&board).await;
        Self { home, clock, logs, relay, rows, requests, board, client }
    }

    /// The sources of the made-up home.
    pub fn board_sources(&self) -> Vec<AppSource> {
        let options = asb_core::sources::RegistryOptions::new(self.home.path(), &self.home.env(), Platform::Linux);
        asb_core::sources::AppSourceRegistry::new(&options).unwrap().read()
    }

    /// The rows of a new scan.
    pub async fn scan(&self) -> Vec<Value> {
        self.scan_with("").await
    }

    pub async fn scan_with(&self, query: &str) -> Vec<Value> {
        let answer = self.client.get(&format!("/api/dashboard?force=1{query}")).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()["threads"].as_array().unwrap().clone()
    }

    /// The row with this ID in a new scan.
    pub async fn row(&self, id: &str) -> Value {
        find(&self.scan().await, id)
    }

    /// The status and the JSON of a POST.
    pub async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let answer = self.client.post(path, body).await;
        (answer.status, answer.json())
    }

    /// The reply of the machine `b` with this board to a member of its group.
    pub async fn export(&self) -> Value {
        let board = self.board.server().snapshot().load(true).await.unwrap();
        let board = board.borrow();
        exported(&board)
    }

    /// A window of the board reports.
    pub async fn show_window(&self, client_id: &str) {
        let report = json!({ "clientId": client_id, "sourcesRevision": null, "profilesRevision": null,
            "profilesVisible": false, "dirty": false });
        assert_eq!(self.post("/api/agent/ui", &report).await.0, 200);
    }

    /// The rows of the reply to a member of the group.
    pub async fn exported(&self) -> Vec<Value> {
        self.export().await["rows"].as_array().unwrap().clone()
    }

    /// The home is for the next engine.
    pub async fn stop(self) -> Home {
        self.board.wake().close();
        self.board.close().await;
        self.home
    }
}

pub fn find(rows: &[Value], id: &str) -> Value {
    rows.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("no row {id}")).clone()
}

/// The group of the machine `a` with made-up members, over the real merge.
pub struct Members {
    group: MachineGroup,
    pub client: Rc<TestClient>,
    timers: Rc<TestTimers>,
    /// The list of each member by its certificate; `None` for one that does not answer.
    lists: Rc<RefCell<HashMap<String, Option<Value>>>>,
    /// The messages and the usage of each member.
    pub activity: Rc<RefCell<Option<Value>>>,
}

impl Members {
    /// The members with these letters and names.
    pub fn new(home: &Home, clock: &TestClock, members: &[(&str, &str)]) -> Self {
        let member = |(letter, name): &(&str, &str)| {
            json!({ "machineId": id(letter), "name": name, "certFingerprint": pin(letter), "port": 4630, "addedBy": id("a"),
                "addedAtMs": 10, "addresses": [{ "kind": "lan", "address": "10.0.0.2" }] })
        };
        let list: Vec<Value> = [("a", "desk")].iter().chain(members).map(member).collect();
        let settings = json!({ "schema": 1, "groupId": "0123456789abcdef", "self": { "machineId": id("a"), "name": "desk" },
            "members": list, "removed": [], "phones": [], "removedPhones": [] });
        home.put("<home>/group.json", &js::stringify(&settings), NOW, 0o600);
        let (client, timers) = (Rc::<TestClient>::default(), Rc::<TestTimers>::default());
        let lists: Rc<RefCell<HashMap<String, Option<Value>>>> = Rc::default();
        let activity = Rc::<RefCell<Option<Value>>>::default();
        let (answers, file, sent) = (lists.clone(), home.at("group.json"), activity.clone());
        client.answers(move |call| {
            let body = answers.borrow().get(&call.fingerprint).cloned().flatten()?;
            Some(match call.path.split('?').next().unwrap() {
                "/peer/v1/hello" => {
                    let machine_id = &call.fingerprint[..16];
                    reply(200, json!({ "api": 1, "machineId": machine_id, "asbVersion": "1.26.0" }))
                }
                "/peer/v1/group" => {
                    let mut group = js::parse(&fs::read_to_string(&file).unwrap()).unwrap();
                    group.as_object_mut().unwrap().shift_remove("self");
                    reply(200, group)
                }
                "/peer/v1/sessions" => reply(200, body),
                "/peer/v1/message" => reply(200, json!({ "sent": true })),
                "/peer/v1/activity" if sent.borrow().is_some() => reply(200, sent.borrow().clone().unwrap()),
                _ => reply(404, json!({ "error": "Route is not available." })),
            })
        });
        let group = MachineGroup::new(GroupOptions {
            now: clock.clock(),
            log: Box::new(|_| {}),
            client: client.clone(),
            timers: timers.clone(),
            ..GroupOptions::new(&home.at("group.json"), AsbVersion::default(), "desk")
        });
        group.set_gateway(Rc::new(TestGateway::new("a", "10.0.0.1")));
        Self { group, client, timers, lists, activity }
    }

    pub fn group(&self) -> MachineGroup {
        self.group.clone()
    }

    /// The next list of the member: these rows with more keys. `None`: it does not answer.
    pub fn list(&self, letter: &str, list: Option<(&[Value], Value)>) {
        let body = list.map(|(rows, more)| {
            let mut body = json!({ "api": 1, "machineId": id(letter), "name": "member", "generatedAtMs": NOW,
                "refreshIntervalMs": 5000, "rows": rows, "keys": {}, "incoming": [] });
            body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            body
        });
        self.lists.borrow_mut().insert(pin(letter), body);
    }

    pub async fn start(&self, board: &Switchboard) {
        self.group.set_server(Rc::new(board.clone()));
        self.group.start().await.unwrap();
        self.idle().await;
        // The engine tells the board about a change of the group. Here the scan of the start can be older than the members.
        let _ = board.server().dashboard(true).await;
    }

    /// Each poller waits with three timers.
    async fn idle(&self) {
        let count = 3 * self.group.pollers().len();
        until("the end of the polls", || self.timers.delays().len() == count).await;
    }

    /// The paths of the requests since the last look that start with this text.
    pub fn asked(&self, start: &str) -> Vec<String> {
        let calls = self.client.calls.take().into_iter();
        calls.map(|call| call.path).filter(|path| path.starts_with(start)).collect()
    }

    pub async fn poll(&self) {
        self.timers.fire_all(&self.timers.delays()).await;
        self.idle().await;
    }
}
