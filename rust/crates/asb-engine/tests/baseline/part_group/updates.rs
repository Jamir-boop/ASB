//! `test/machine-update.test.mjs`: the tests of the group. The package, the saved state, and the updater program are in the part of the updater.

use std::collections::{HashMap, HashSet};

use asb_core::machine_group::{member_versions_path, object};

use super::version::{UpdateState, UpdateStatus, newer_asb};
use super::*;
use crate::part_group::machine_group::{asb, empty_export};

const FAILED: &str = "The installation failed.";

fn build(letter: &str) -> String {
    letter.repeat(40)
}

fn own() -> AsbVersion {
    asb("1.26.0", &build("a"), 1000)
}

fn newer() -> AsbVersion {
    asb("1.26.0", &build("b"), 2000)
}

fn hello_of(version: &AsbVersion, extra: Value) -> Value {
    with(&object(version.fields()).to_value(), extra)
}

#[test]
fn newer_is_a_higher_version_or_the_same_version_with_a_later_other_build() {
    let (old, new) = (build("a"), build("b"));
    for (version, build, build_at_ms, wanted) in [
        ("1.27.0", &*old, 1000, true),
        ("1.26.10", "", 0, true),
        ("2.0.0", &new, 1, true),
        ("1.25.9", &new, 9000, false),
        ("1.26.0", &old, 1000, false),
        ("1.26.0", &new, 2000, true),
        ("1.26.0", &new, 1000, false),
        ("1.26.0", &new, 500, false),
        ("1.26.0", &old, 2000, false),
        ("1.26.0", "", 0, false),
        ("1.26.0-rc.1", &new, 2000, false),
        ("", &new, 2000, false),
        ("test", &new, 2000, false),
    ] {
        assert_eq!(newer_asb(&asb(version, build, build_at_ms), &own()), wanted, "{version} {build} {build_at_ms}");
    }
    assert!(!newer_asb(&newer(), &asb("1.26.0", "", 0)));
    assert!(newer_asb(&own(), &asb("1.26.0-rc.1", &new, 2000)));
}

/// An updater that keeps what it gets.
#[derive(Default)]
struct TestUpdater {
    refusal: &'static str,
    tried: RefCell<Vec<String>>,
    pulled: Rc<RefCell<Vec<Value>>>,
}

impl GroupUpdater for TestUpdater {
    fn refusal(&self) -> String {
        self.refusal.into()
    }

    fn state(&self) -> LocalFuture<UpdateStatus> {
        ready(UpdateStatus::default())
    }

    fn start(&self, fetch_package: FetchPackage) -> LocalFuture<Result<(), GroupError>> {
        let pulled = self.pulled.clone();
        Box::pin(async move {
            let package = fetch_package.await?;
            pulled.borrow_mut().push(package.to_value());
            Ok(())
        })
    }

    fn tried(&self, build: &str) -> LocalFuture<bool> {
        ready(self.tried.borrow().iter().any(|tried| tried == build))
    }

    fn mark_tried(&self, build: &str) -> LocalFuture<Result<(), HttpError>> {
        self.tried.borrow_mut().push(build.into());
        ready(Ok(()))
    }

    fn package(&self, _: Vec<(String, String)>) -> LocalFuture<Result<asb_engine::gateway::TextReply, HttpError>> {
        ready(Err(HttpError::new(500, "not in this test")))
    }
}

/// The machine `a` with the members `b` and `c`.
struct Fleet {
    world: World,
    machine: MachineGroup,
    updater: Rc<TestUpdater>,
    /// The hello fields of a member that answers, by its letter.
    hellos: Rc<RefCell<HashMap<&'static str, Value>>>,
    online: Rc<RefCell<HashSet<&'static str>>>,
    /// The reply to a package or update request.
    answer: Rc<RefCell<Option<(u16, Value)>>>,
}

impl Fleet {
    async fn new(hellos: impl IntoIterator<Item = (&'static str, Value)>, refusal: &'static str) -> Self {
        let members = json!([member("a", "debian"), member("b", "homeLP"), member("c", "workLP")]);
        Self::in_world(World::with_group(&group(members, json!({}))), hellos, refusal).await
    }

    async fn in_world(
        world: World,
        hellos: impl IntoIterator<Item = (&'static str, Value)>,
        refusal: &'static str,
    ) -> Self {
        let hellos: Rc<RefCell<HashMap<_, _>>> = Rc::new(RefCell::new(hellos.into_iter().collect()));
        let online: Rc<RefCell<HashSet<&str>>> = Rc::default();
        let answer: Rc<RefCell<Option<(u16, Value)>>> = Rc::default();
        let (known, up, next) = (hellos.clone(), online.clone(), answer.clone());
        world.client.answers(move |call| {
            let letter = &call.fingerprint[..1];
            Some(match call.path.split('?').next().unwrap() {
                "/peer/v1/hello" if known.borrow().contains_key(letter) => {
                    reply(200, with(&known.borrow()[letter], json!({ "machineId": id(letter) })))
                }
                "/peer/v1/sessions" if up.borrow().contains(letter) => {
                    reply(200, with(&empty_export(letter), json!({ "refreshIntervalMs": 2000 })))
                }
                "/peer/v1/package" | "/peer/v1/update" => {
                    let (status, body) =
                        next.borrow().clone().unwrap_or_else(|| (200, json!({ "started": true, "from": letter })));
                    reply(status, body)
                }
                _ => reply(503, Value::Null),
            })
        });
        let updater = Rc::new(TestUpdater { refusal, ..TestUpdater::default() });
        let machine = world.group_with(|options| {
            options.asb = own();
            options.updater = Some(updater.clone());
        });
        Self { world, machine, updater, hellos, online, answer }
    }

    async fn started(self) -> Self {
        self.machine.start().await.unwrap();
        settle().await;
        self
    }

    fn says(&self, letter: &'static str, hello: Value) {
        self.hellos.borrow_mut().insert(letter, hello);
    }

    /// The machine with this letter answers its list requests from now on, or stops.
    async fn set_online(&self, letter: &'static str, is_online: bool) {
        if is_online {
            self.online.borrow_mut().insert(letter)
        } else {
            self.online.borrow_mut().remove(letter)
        };
        for _ in 0..12 {
            if poller(&self.machine, letter).state().is_online == is_online {
                return;
            }
            self.world.timers.fire_all(&[2000, 5000, 10_000, 30_000]).await;
        }
        panic!("{letter} {is_online}");
    }

    /// The hello of each member.
    async fn hello(&self) {
        self.world.timers.fire_all(&[60_000]).await;
    }

    /// The letter, the path, and the time limit of the package and update requests since the last look.
    fn requests(&self) -> Vec<(String, String, u128)> {
        let calls = self.world.client.calls.take().into_iter();
        let calls =
            calls.filter(|call| ["/peer/v1/package", "/peer/v1/update"].iter().any(|path| call.path.starts_with(path)));
        calls.map(|call| (call.fingerprint[..1].to_owned(), call.path, call.timeout.as_millis())).collect()
    }

    /// The entry of a member in the status.
    async fn view(&self, letter: &str) -> Value {
        let members = status(&self.machine).await["members"].take();
        members.as_array().unwrap().iter().find(|member| member["machineId"] == *id(letter)).unwrap().clone()
    }

    async fn update(&self, letter: &str) -> Result<GroupStatus, GroupError> {
        self.machine.update(&id(letter)).await
    }

    async fn set(&self, name: &str, is_on: bool) -> Value {
        let status = self.machine.set_settings(vec![(name.into(), is_on)]).await.unwrap().json.to_value();
        json!([status["boardSync"], status["autoUpdate"]])
    }
}

fn package_from(letter: &str) -> (String, String, u128) {
    (letter.into(), "/peer/v1/package?system=linux-x64".into(), 60_000)
}

#[test]
fn the_automatic_update_takes_the_newest_online_member_tries_each_build_one_time_and_waits_for_open_requests_and_a_hidden_wake()
 {
    run(async {
        let third = asb("1.26.0", &build("c"), 3000);
        let can_update = json!({ "canUpdate": true });
        let fleet = Fleet::new([("b", hello_of(&newer(), can_update)), ("c", hello_of(&third, json!({})))], "").await;
        fs::write(group_settings_path(&fleet.world.file), r#"{"schema":1,"autoUpdate":true}"#).unwrap();
        let fleet = fleet.started().await;
        let server = TestServer::of(&fleet.machine, Board::default);
        fleet.hello().await;
        // No member is online yet.
        let nothing = || assert_eq!((fleet.requests(), &*fleet.updater.tried.borrow()), (vec![], &vec![]));
        nothing();
        server.opens("row", json!({ "kind": "question" }));
        fleet.set_online("b", true).await;
        fleet.set_online("c", true).await;
        fleet.hello().await;
        nothing();
        server.requests.take();
        server.has_wake.set(true);
        fleet.hello().await;
        nothing();
        server.has_wake.set(false);
        fleet.hello().await;
        assert_eq!((fleet.requests(), &*fleet.updater.tried.borrow()), (vec![package_from("c")], &vec![build("c")]));
        fleet.hello().await;
        assert_eq!(fleet.requests(), []);
        // Older and equal builds never start an update.
        fleet.says("b", hello_of(&asb("1.26.0", &build("b"), 500), json!({})));
        fleet.says("c", hello_of(&own(), json!({})));
        fleet.hello().await;
        fleet.updater.tried.take();
        fleet.hello().await;
        nothing();
        // Off: nothing. The button always tries again.
        fleet.says("b", hello_of(&newer(), json!({})));
        fleet.set("autoUpdate", false).await;
        fleet.hello().await;
        nothing();
        fleet.updater.tried.borrow_mut().push(build("b"));
        fleet.update("a").await.unwrap();
        assert_eq!(fleet.requests(), [package_from("b")]);
        assert_eq!(fleet.updater.pulled.borrow().len(), 2);
        // A failed download is not a try: the next hello asks again.
        fleet.updater.tried.take();
        fleet.answer.replace(Some((500, Value::Null)));
        fleet.set("autoUpdate", true).await;
        fleet.hello().await;
        fleet.hello().await;
        assert_eq!((fleet.requests(), fleet.updater.tried.borrow().len()), (vec![package_from("b"); 2], 0));
        fleet.machine.stop().await;
    });
}

#[test]
fn each_settings_write_keeps_the_other_key_also_after_a_restart() {
    run(async {
        let fleet = Fleet::new([], "").await.started().await;
        let shown = async |fleet: &Fleet| {
            let status = status(&fleet.machine).await;
            json!([status["boardSync"], status["autoUpdate"]])
        };
        assert_eq!(shown(&fleet).await, json!([true, false]));
        assert_eq!(fleet.set("autoUpdate", true).await, json!([true, true]));
        assert_eq!(fleet.set("boardSync", false).await, json!([false, true]));
        let saved = fs::read_to_string(group_settings_path(&fleet.world.file)).unwrap();
        assert_eq!(js::parse(&saved).unwrap(), json!({ "schema": 1, "boardSync": false, "autoUpdate": true }));
        fleet.machine.stop().await;
        let again = Fleet::in_world(fleet.world, [], "").await.started().await;
        assert_eq!(shown(&again).await, json!([false, true]));
        let both = vec![("boardSync".to_owned(), true), ("autoUpdate".to_owned(), false)];
        again.machine.set_settings(both).await.unwrap();
        assert_eq!(shown(&again).await, json!([true, false]));
        again.machine.stop().await;
    });
}

#[test]
fn an_offline_member_keeps_its_last_known_version_after_a_restart_and_a_removed_machine_leaves_the_file() {
    run(async {
        let hellos = [("b", hello_of(&newer(), json!({ "canUpdate": true }))), ("c", hello_of(&own(), json!({})))];
        let first = Fleet::new(hellos, "").await.started().await;
        let file = member_versions_path(&first.world.file);
        let saved = || js::parse(&fs::read_to_string(&file).unwrap_or_default()).unwrap_or_default();
        let version = |version: AsbVersion| object(version.fields()).to_value();
        let both = json!({ "schema": 1, "members": { id("b"): version(newer()), id("c"): version(own()) } });
        until("the saved versions", || saved() == both).await;
        // The same versions write nothing.
        fs::write(&file, "").unwrap();
        first.hello().await;
        status(&first.machine).await;
        assert_eq!(fs::read_to_string(&file).unwrap(), "");
        fs::write(&file, js::stringify(&both)).unwrap();
        first.machine.stop().await;
        let second = Fleet::in_world(first.world, [], "").await.started().await;
        let view = second.view("b").await;
        let names = ["online", "asbVersion", "asbBuild", "asbBuildAtMs", "canUpdate", "update"];
        let idle = json!({ "state": "idle", "error": "" });
        assert_eq!(
            names.map(|name| view[name].clone()).to_vec(),
            [json!(false), json!("1.26.0"), json!(build("b")), json!(2000), json!(false), idle]
        );
        second.machine.remove(&id("c")).await.unwrap();
        until("the version of the removed machine goes", || {
            saved()["members"].as_object().is_some_and(|members| members.keys().eq([&id("b")]))
        })
        .await;
        second.machine.stop().await;
    });
}

#[test]
fn an_update_of_another_member_runs_until_its_hello_shows_a_new_build_a_failure_or_10_minutes() {
    run(async {
        let third = asb("1.26.0", &build("c"), 500);
        let idle = json!({ "canUpdate": true });
        let failed = json!({ "canUpdate": true, "update": { "state": "failed", "error": FAILED } });
        let fleet = Fleet::new([("b", hello_of(&third, failed.clone()))], "").await.started().await;
        let shown = async || fleet.view("b").await["update"].clone();
        assert_eq!(refused(fleet.update("b").await), refusal(409, "homeLP is offline."));
        fleet.set_online("b", true).await;
        assert_eq!((&fleet.view("b").await["canUpdate"], shown().await), (&json!(true), failed["update"].clone()));
        fleet.requests();
        let running = json!({ "state": "running", "error": "" });
        assert_eq!(fleet.update("b").await.unwrap().json.to_value()["members"][1]["update"], running);
        assert_eq!(fleet.requests(), [("b".into(), "/peer/v1/update".into(), u128::from(UPDATE_START_MS))]);
        assert_eq!(refused(fleet.update("b").await), refusal(409, "An update runs already."));
        // The hello comes each 5 s now, and the member can be offline in the middle.
        fleet.says("b", hello_of(&third, json!({ "canUpdate": true, "update": running })));
        let hellos =
            || fleet.world.client.take("/peer/v1/hello").iter().filter(|call| call.fingerprint == pin("b")).count();
        hellos();
        fleet.world.timers.fire(5000).await;
        assert_eq!(hellos(), 1);
        fleet.hellos.borrow_mut().clear();
        fleet.set_online("b", false).await;
        assert!(hellos() >= 1);
        assert_eq!(
            (shown().await["state"].clone(), &fleet.view("b").await["canUpdate"]),
            (json!("running"), &json!(false))
        );
        let state = json!({ "canUpdate": true, "update": { "state": "idle", "error": "" } });
        fleet.says("b", hello_of(&own(), state));
        fleet.set_online("b", true).await;
        fleet.world.timers.fire_all(&[5000]).await;
        let view = fleet.view("b").await;
        assert_eq!([&view["update"]["state"], &view["asbBuild"]], [&json!("idle"), &json!(build("a"))]);
        hellos();
        fleet.world.timers.fire_all(&[5000]).await;
        assert_eq!(hellos(), 0);

        let error = refusal(409, "homeLP has this version or a newer one.");
        assert_eq!(refused(fleet.update("b").await), error);
        fleet.says("b", hello_of(&third, idle));
        fleet.hello().await;
        fleet.update("b").await.unwrap();
        fleet.says("b", hello_of(&third, failed.clone()));
        fleet.world.timers.fire_all(&[5000]).await;
        assert_eq!(shown().await, failed["update"]);
        fleet.update("b").await.unwrap();
        fleet.hellos.borrow_mut().clear();
        fleet.world.advance(600_000);
        assert_eq!(shown().await, json!({ "state": "failed", "error": "The update did not finish." }));
        let text = "ASB cannot get the new version from debian.";
        fleet.answer.replace(Some((409, json!({ "error": text }))));
        assert_eq!(refused(fleet.update("b").await), refusal(409, text));
        let error = refusal(409, "No machine with this ID is in the group.");
        assert_eq!(refused(fleet.update("d").await), error);
        fleet.machine.stop().await;
    });
}

#[test]
fn the_own_update_refuses_without_a_newer_member_and_hello_carries_can_update_and_the_update_state() {
    run(async {
        let fleet = Fleet::new([("b", hello_of(&own(), json!({})))], "").await.started().await;
        fleet.set_online("b", true).await;
        assert_eq!(refused(fleet.update("a").await), refusal(409, "This machine has the newest version."));
        let hello = fleet.machine.hello().await.unwrap().to_value();
        assert_eq!(
            json!([hello["canUpdate"], hello["update"]]),
            json!([true, UpdateStatus::default().to_json().to_value()])
        );
        let told = async || both(asb_engine::gateway::PeerRoutes::update(&fleet.machine, pin("b")).await);
        assert_eq!(told().await, json!([200, { "started": true }]));
        assert_eq!(fleet.requests(), [package_from("b")]);
        fleet.answer.replace(Some((500, Value::Null)));
        assert_eq!(told().await, failure(409, "ASB cannot get the new version from homeLP."));
        fleet.machine.stop().await;
        const SOURCE: &str = "This ASB runs from a source folder.";
        let source = Fleet::new([], SOURCE).await.started().await;
        assert_eq!(status(&source.machine).await["self"]["canUpdate"], false);
        assert_eq!(refused(source.update("a").await), refusal(409, SOURCE));
        source.machine.stop().await;
    });
}

/// c4eab9d: a member that has no files for this system says so with a 409.
#[test]
fn after_a_409_the_next_online_member_with_the_same_version_and_build_gets_the_package_request() {
    run(async {
        let hellos = ["b", "c"].map(|letter| (letter, hello_of(&newer(), json!({}))));
        let fleet = Fleet::new(hellos, "").await.started().await;
        fleet.set_online("b", true).await;
        fleet.set_online("c", true).await;
        fleet.requests();
        let text = "ASB has no files for this system.";
        fleet.answer.replace(Some((409, json!({ "error": text }))));
        assert_eq!(refused(fleet.update("a").await), refusal(409, text));
        assert_eq!(fleet.requests(), [package_from("b"), package_from("c")]);
        fleet.answer.replace(Some((500, Value::Null)));
        assert_eq!(refused(fleet.update("a").await), refusal(409, "ASB cannot get the new version from homeLP."));
        assert_eq!(fleet.requests(), [package_from("b")]);
        assert_eq!(poller(&fleet.machine, "b").state().member.update.state, UpdateState::Idle);
        fleet.machine.stop().await;
    });
}

#[test]
fn saved_member_versions_ignore_invalid_machine_ids_and_malformed_lists() {
    use asb_core::machine_group::{load_member_versions, save_group};
    let folder = TempDir::new().unwrap();
    let file = at(&folder, "group.json");
    for (members, expected) in [
        (json!({(id("a")): {}}), vec![id("a")]),
        (json!({"short": {}, (id("b")): {}}), vec![id("b")]),
        (json!({(id("g")): {}}), vec![]),
        (json!([]), vec![]),
        (Value::Null, vec![]),
    ] {
        save_group(&member_versions_path(&file), &json!({"schema":1,"members":members}).into()).unwrap();
        let ids: Vec<_> = load_member_versions(&file).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, expected);
    }
}

#[test]
fn an_update_of_a_member_that_cannot_install_or_does_not_confirm_the_start_is_refused() {
    run(async {
        let old = asb("1.26.0", &build("c"), 500);
        let fleet = Fleet::new([("b", hello_of(&old, json!({ "canUpdate": false })))], "").await.started().await;
        fleet.set_online("b", true).await;
        fleet.requests();
        assert_eq!(refused(fleet.update("b").await), refusal(409, "homeLP cannot install an update from here."));
        assert_eq!(fleet.requests(), []);
        fleet.says("b", hello_of(&old, json!({ "canUpdate": true })));
        fleet.hello().await;
        for answer in [(200, json!({})), (200, json!({ "started": false })), (500, json!({ "error": "no" }))] {
            fleet.answer.replace(Some(answer));
            assert_eq!(refused(fleet.update("b").await), refusal(409, "homeLP did not start the update."));
            assert_ne!(fleet.view("b").await["update"]["state"], "running");
        }
        fleet.machine.stop().await;
    });
}
