//! The tests of `runUpdate` in `test/machine-update.test.mjs`, each with the names of 1.26.0 and of 2.x. The calls have the names of 1.26.0 (`World::plain`).

use std::sync::LazyLock;

use asb::updater::{NOT_BACK, WENT_BACK};
use asb_core::machine_group::AsbVersion;
use asb_core::platform::{Env, Platform};
use asb_engine::group::GroupUpdater as _;
use asb_engine::group::version::{UpdateState, UpdateStatus};
use asb_engine::update::{MachineUpdate, UpdateOptions};
use serde_json::{Value, json};
use tokio::task::LocalSet;

use super::world::{Names, Played, World};
use super::*;

static LINES: LazyLock<Value> = LazyLock::new(|| {
    let fixture: Value = serde_json::from_str(include_str!("../fixtures/package-update.json")).unwrap();
    fixture["lines"].clone()
});
const SHOW: &str = "systemctl --user show -p MainPID --value asb.service | 120000";
const RESTART: &str = "systemctl --user restart asb.service | 120000";
const STOP: &str = "<home>/bin/asb engine stop | 120000";
const START: &str = "<home>/bin/asb engine start | 120000";

/// Each process ends at the first request, and the new engine answers at once.
fn story(platform: &str, changes: Value) -> Value {
    let is_windows = platform == "win32";
    let mut story = json!({
        "platform": platform, "kind": if is_windows { "npm" } else { "user" }, "processes": [], "steps": {}, "launcher": !is_windows,
        "noLauncherFile": false, "mainPid": "5000077\n", "npm": "next", "changes": ["build"], "packs": { "new": true, "old": true },
        "starts": { "new": 0, "old": 0 }, "replyMs": 0, "spawnError": false,
    });
    for (name, value) in changes.as_object().unwrap() {
        story[name] = value.clone();
    }
    story
}

/// A process with its waits after a request to end, by force or not, and after the stop of the engine.
fn process(pid: i32, name: &str, term: Value, kill: Value, stop: Value) -> Value {
    json!({ "pid": pid, "name": name, "term": term, "kill": kill, "stop": stop })
}

fn failed(when: &str) -> Value {
    json!({ "fail": when, "ms": 0, "out": "", "err": "" })
}

fn wait<T>(work: impl Future<Output = T>) -> T {
    LocalSet::new().block_on(&asb_engine::runtime().unwrap(), work)
}

fn each(story: &Value, check: impl Fn(Played)) {
    for names in [Names::Of1x, Names::Of2x] {
        let world = World::new(story, &LINES, names);
        let asb = AsbVersion { build: OLD.into(), ..AsbVersion::default() };
        let options = UpdateOptions::new(asb, &world.root, &Env::new(), Platform::Linux, "/home");
        let engine = MachineUpdate::new(UpdateOptions { directory: world.directory.clone(), ..options });
        wait(async { engine.mark_tried(NEW).await }).unwrap();
        let played = world.play();
        // The old engine shows the failure, and its automatic update does not take this build again.
        let (_, error, _) = state(&played);
        let failed = UpdateStatus { state: UpdateState::Failed, error: (&*error).into() };
        assert_eq!(wait(async { engine.state().await }), if played.is_done { UpdateStatus::default() } else { failed });
        assert!(wait(async { engine.tried(NEW).await }));
        check(played);
    }
}

/// The calls without the search of processes.
fn calls(played: &Played) -> Vec<String> {
    let calls = played.calls.iter().filter(|call| !call.starts_with("processes"));
    calls.map(|call| call.replace(NEW, "<build>")).collect()
}

fn install(folder: &str) -> String {
    format!(
        "/node/bin/node <update>/<build>/{folder}/scripts/asb-package.mjs install | XDG_DATA_HOME=<home>/share | 300000"
    )
}

/// What the updater says at its end, and the build that is installed then.
fn state(played: &Played) -> (String, String, &str) {
    let state: Value = serde_json::from_str(&played.state).unwrap();
    assert_eq!((&state["schema"], &state["build"], &state["from"]), (&json!(1), &json!(NEW), &json!(OLD)));
    assert_eq!((&state["startedAtMs"], played.is_done), (&json!(1000), state["state"] == "done"));
    let field = |name: &str| state[name].as_str().unwrap().to_owned();
    (field("state"), field("error"), &played.installed)
}

fn done() -> (String, String, &'static str) {
    ("done".into(), String::new(), NEW)
}

/// The old ASB is installed at the end.
fn failure(error: &str) -> (String, String, &'static str) {
    ("failed".into(), error.into(), OLD)
}

fn linux_board() -> Value {
    json!([
        process(5_000_005, "otherBoard", json!(0), json!(0), Value::Null),
        process(5_000_009, "board", json!(0), json!(0), Value::Null),
        process(5_000_010, "tray", json!(0), json!(0), Value::Null)
    ])
}

#[test]
fn the_linux_updater_installs_restarts_the_user_service_and_opens_only_the_board_of_this_install_again() {
    each(&story("linux", json!({ "processes": linux_board() })), |played| {
        let wanted = [SHOW, &install("package"), RESTART, "kill 5000009 SIGTERM", "open <home>/bin/asb"];
        assert_eq!(calls(&played), wanted);
        assert_eq!(state(&played), done());
    });
}

#[test]
fn the_linux_updater_without_the_user_service_stops_and_starts_the_engine_and_opens_no_board_that_was_closed() {
    each(&story("linux", json!({ "mainPid": "0\n" })), |played| {
        assert_eq!(calls(&played), [SHOW, &install("package"), STOP, START]);
        assert_eq!(state(&played), done());
    });
}

#[test]
fn an_install_that_fails_before_it_replaces_a_file_keeps_the_engine_running_and_the_board_open() {
    let steps = json!({ "install-new": failed("before") });
    each(&story("linux", json!({ "processes": linux_board(), "steps": steps })), |played| {
        assert_eq!(calls(&played), [SHOW, &install("package"), START]);
        assert_eq!(state(&played), failure("The installation failed."));
    });
}

#[test]
fn the_linux_updater_installs_the_old_asb_again_when_the_new_engine_does_not_start_or_the_install_fails_late() {
    // Only the new engine that hangs in the folder of its own version gets a signal.
    let processes = json!([
        process(5_000_031, "newEngine", Value::Null, json!(0), Value::Null),
        process(5_000_032, "otherEngine", Value::Null, json!(0), Value::Null),
        process(5_000_033, "connector", Value::Null, json!(0), Value::Null)
    ]);
    let starts = json!({ "new": null, "old": 0 });
    each(&story("linux", json!({ "processes": processes, "starts": starts })), |played| {
        let (stop, reset) =
            ("systemctl --user stop asb.service | 120000", "systemctl --user reset-failed asb.service | 120000");
        let kill = "kill 5000031 SIGKILL";
        let wanted = [SHOW, &install("package"), RESTART, stop, reset, kill, &install("previous"), RESTART, START];
        assert_eq!(calls(&played), wanted);
        assert_eq!(state(&played), failure(WENT_BACK));
    });
    // The broken `asb engine stop` does not block the way back.
    let changes =
        json!({ "mainPid": "0\n", "starts": starts, "steps": { "stop": failed("before") }, "startsAlone": true });
    each(&story("linux", changes), |played| {
        let wanted = [SHOW, &install("package"), STOP, STOP, &install("previous"), STOP, START];
        assert_eq!(calls(&played), wanted);
        assert_eq!(state(&played), failure(WENT_BACK));
    });
    each(&story("linux", json!({ "steps": { "install-new": failed("after") } })), |played| {
        assert_eq!(state(&played), failure(WENT_BACK));
    });
}

#[test]
fn an_update_that_cannot_go_back_says_so() {
    let starts = json!({ "new": null, "old": null });
    let steps = json!({ "install-old": failed("before") });
    each(&story("linux", json!({ "starts": starts, "steps": steps })), |played| {
        assert_eq!(state(&played), ("failed".into(), NOT_BACK.into(), NEW));
        assert_eq!(calls(&played).last().unwrap(), START);
    });
    each(&story("linux", json!({ "starts": starts })), |played| assert_eq!(state(&played), failure(NOT_BACK)));
}

const NPM: &str = "C:/node/node.exe C:/node/node_modules/npm/bin/npm-cli.js";

fn windows_asb(word: &str) -> String {
    format!("C:/node/node.exe <root>/scripts/asb.mjs engine {word} | 120000")
}

fn pack(from: &str, to: &str) -> String {
    format!("{NPM} pack <update>/<build>/{from} --pack-destination <update>/<build>/{to} | 300000")
}

fn npm_install(from: &str) -> String {
    let archive = format!("<update>/<build>/{from}/agent-switch-board-1.0.0.tgz");
    format!("{NPM} install -g --prefix <home>/npm --offline --no-audit --no-fund {archive} | 300000")
}

fn end(pid: i32, is_forced: bool) -> String {
    format!("taskkill {}/PID {pid} | 120000", if is_forced { "/F " } else { "" })
}

const OPEN: &str = "open -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"<root>/scripts/asb-tray.ps1\" \"C:/node/node.exe\" -Open";

fn windows_engine(stop: &Value) -> [Value; 3] {
    [(5_000_011, "tray"), (5_000_012, "engine"), (5_000_013, "relay")]
        .map(|(pid, name)| process(pid, name, Value::Null, json!(0), stop.clone()))
}

#[test]
fn the_windows_updater_stops_the_engine_closes_the_board_before_the_install_and_opens_it_again() {
    let mut processes = windows_engine(&json!(900)).to_vec();
    processes.push(process(5_000_014, "opener", Value::Null, json!(0), Value::Null));
    processes.push(process(5_000_015, "launcher", Value::Null, json!(0), Value::Null));
    processes.push(process(5_000_021, "board", Value::Null, json!(0), Value::Null));
    each(&story("win32", json!({ "processes": processes })), |played| {
        let ends = [end(5_000_021, false), end(5_000_021, true), end(5_000_014, true), end(5_000_015, true)];
        let start = [pack("package/", "new"), windows_asb("stop")];
        let wanted = [&start[..], &ends, &[npm_install("new"), windows_asb("install"), OPEN.into()]].concat();
        assert_eq!(calls(&played), wanted);
        assert_eq!(state(&played), done());
    });
}

#[test]
fn the_windows_updater_installs_the_old_asb_again_when_the_new_engine_does_not_start_and_opens_the_board() {
    // The new engine hangs: its stop command ends nothing.
    let mut processes = windows_engine(&json!(0)).to_vec();
    processes.push(process(5_000_021, "board", json!(0), json!(0), Value::Null));
    for (pid, name) in [(5_000_031, "tray"), (5_000_032, "engine"), (5_000_033, "relay")] {
        let mut new = process(pid, name, Value::Null, json!(0), json!(0));
        new["isOfNew"] = json!(true);
        processes.push(new);
    }
    let changes = json!({ "processes": processes, "starts": { "new": null, "old": 0 }, "steps": { "engine-install": failed("after") } });
    each(&story("win32", changes), |played| {
        let wanted = [
            pack("package/", "new"),
            windows_asb("stop"),
            end(5_000_021, false),
            npm_install("new"),
            windows_asb("install"),
            pack("previous", "old"),
            windows_asb("stop"),
            end(5_000_031, true),
            end(5_000_032, true),
            end(5_000_033, true),
            npm_install("old"),
            windows_asb("install"),
            windows_asb("start"),
            OPEN.into(),
        ];
        assert_eq!(calls(&played), wanted);
        assert_eq!(state(&played), failure(WENT_BACK));
    });
    let steps = json!({ "install-old": failed("before") });
    each(&story("win32", json!({ "starts": { "new": null, "old": null }, "steps": steps })), |played| {
        assert_eq!(state(&played), ("failed".into(), NOT_BACK.into(), NEW));
        assert_eq!(calls(&played).last(), Some(&windows_asb("start")));
    });
    // npm fails when a part of the folder is new already.
    each(&story("win32", json!({ "steps": { "install-new": failed("after") } })), |played| {
        assert_eq!(state(&played), failure(WENT_BACK));
    });
}

#[test]
fn a_windows_update_that_replaces_nothing_starts_the_old_engine_again_and_opens_the_board() {
    let board = process(5_000_021, "board", json!(0), json!(0), Value::Null);
    let steps = json!({ "install-new": failed("before") });
    each(&story("win32", json!({ "processes": [board], "steps": steps })), |played| {
        let calls = calls(&played);
        assert_eq!(
            calls[calls.len() - 4..],
            [end(5_000_021, false), npm_install("new"), windows_asb("start"), OPEN.into()]
        );
        assert_eq!(state(&played), failure("The installation failed."));
    });
    let stuck = windows_engine(&Value::Null);
    each(&story("win32", json!({ "processes": stuck })), |played| {
        assert_eq!(calls(&played)[1..], [windows_asb("stop"), windows_asb("start")]);
        assert_eq!(state(&played), failure("The old ASB engine did not stop."));
    });
    each(&story("win32", json!({ "processes": stuck, "npm": "none" })), |played| {
        assert_eq!(calls(&played), [windows_asb("start")]);
        assert_eq!(state(&played), failure("ASB did not find npm."));
    });
}
