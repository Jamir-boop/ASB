//! `test/asb-features.test.mjs`, and the feature tests of `asb-group.test.mjs`, `asb-package.test.mjs`, `platform-paths.test.mjs`, and
//! `windows-phone-hooks.test.mjs`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;

use asb::features::phone::{PhoneSetup, firewall_command};
use asb::features::{
    Action, Feature, FeatureContext, FeatureId, Outcome, State, add_default_features, change_features, list_features,
    run_postinstall,
};
use asb_core::hook_install::HookAction;
use asb_core::hook_install::mcode::{change_mcode_hook, mcode_hook_status};
use asb_core::platform::{Env, Platform};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::engine::Engine;
use super::fake::{Fake, PANEL_UUID, ROOT, block_on, no_apps};
use super::setup::{phone, replies};

const USAGE: &str = "Usage: asb features [list] [--json] | add <id>... [--json] | remove <id>... [--json]";

fn all_apps() -> Value {
    json!({ "agy": { "registered": true }, "pi": { "detected": true, "extension": "current", "directory": "/pi" },
        "codex": [{ "home": "/fake", "plugin": { "installed": true } }],
        "claude": { "detected": true, "home": "/claude", "skill": "modified" },
        "opencode": { "detected": true, "config": "/open", "plugin": "ok" } })
}

struct Fixture {
    fake: Fake,
    _folder: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let fake = Fake { gnome_shell_major: 46.0, ..Fake::new(folder.path().to_str().unwrap()) };
        let fixture = Self { fake, _folder: folder };
        fixture.set_hooks("not found", "not found", "not installed");
        fixture
    }

    fn set_hooks(&self, claude: &'static str, codex: &'static str, agy: &'static str) {
        self.fake.hooks.replace(Some(BTreeMap::from([("claude", claude), ("codex", codex), ("agy", agy)])));
    }

    fn json(&self, args: &[&str], expected: i32) -> Value {
        self.fake.out.take();
        assert_eq!(self.fake.features(&[args, &["--json"]].concat()), expected, "{:?}", self.fake.out);
        assert!(self.fake.err.borrow().is_empty());
        let out = self.fake.take_out();
        assert_eq!(out.len(), 1);
        serde_json::from_str(&out[0]).unwrap()
    }

    fn rows(&self) -> Vec<Value> {
        self.json(&[], 0)["features"].as_array().unwrap().clone()
    }

    fn results(&self, args: &[&str], expected: i32) -> Vec<Value> {
        self.json(args, expected)["results"].as_array().unwrap().clone()
    }

    fn make_gemini(&self) {
        fs::create_dir(self.fake.path(".gemini")).unwrap();
    }

    fn all_on(&self) {
        self.make_gemini();
        self.set_hooks("installed", "installed", "installed");
        self.fake.bridge.state.replace(all_apps());
        self.fake.extensions.replace(Some(vec![PANEL_UUID.to_owned()]));
        self.fake.save("phone", &json!({ "enabled": true, "bindAddresses": ["192.168.1.1", "10.0.0.1"] }));
        self.fake.save(
            "connector",
            &json!({ "schema": 2, "publicUrl": "https://private.invalid",
                "connectors": { "a": { "token": "private-token", "secret": "private-secret" }, "b": {} } }),
        );
        let id = "a".repeat(16);
        self.fake.save(
            "group",
            &json!({ "schema": 1, "groupId": "b".repeat(16), "self": { "machineId": id, "name": "desk" }, "phones": [],
                "removed": [], "removedPhones": [], "members": [{ "machineId": id, "name": "desk",
                    "certFingerprint": "a".repeat(64), "port": 4630, "addedBy": id, "addedAtMs": 1,
                    "addresses": [{ "kind": "lan", "address": "192.168.1.1" }] }] }),
        );
    }

    /// The hook and Bridge calls of one more setup.
    fn set_up(&self, args: &[&str]) -> Vec<String> {
        self.fake.hook_calls.take();
        self.fake.bridge.calls.take();
        self.fake.out.take();
        assert_eq!(self.fake.setup(args, &mut &b"\n"[..]), 0, "{:?}", self.fake.err);
        [self.fake.hook_calls.take(), self.fake.bridge.calls.take()].concat()
    }

    fn features_json(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.fake.path("config/asb/features.json")).unwrap()).unwrap()
    }

    fn update(&self) {
        self.fake.with(|context| add_default_features(&context, &[], true)).unwrap();
    }
}

fn column(rows: &[Value], name: &str) -> Value {
    rows.iter().map(|row| row[name].clone()).collect()
}

fn running(fixture: &mut Fixture) {
    fixture.fake.runtime = Some(asb::instance::ServiceRuntime { pid: 1, port: 1, source_token: "0".repeat(64) });
}

#[test]
fn list_uses_the_existing_stores_and_exposes_only_display_fields() {
    let fixture = Fixture::new();
    let empty = fixture.rows();
    let ids = ["bridge", "phone", "phone-answers", "agy-sessions", "pi-sessions", "panel", "group", "connector"];
    assert_eq!(column(&empty, "id"), json!(ids));
    assert_eq!(column(&empty, "switch"), json!([false, false, true, true, true, true, false, false]));
    assert_eq!(
        column(&empty, "page"),
        json!(["profiles", "phone", "phone", null, null, null, "machines", "ai-accounts"])
    );
    assert_eq!((&empty[4]["name"], &empty[7]["name"]), (&json!("Pi sessions"), &json!("AI accounts")));
    assert_eq!(
        column(&empty, "state"),
        json!(["unavailable", "off", "unavailable", "unavailable", "unavailable", "off", "off", "off"])
    );
    assert_eq!(empty[4]["detail"], "Pi is not installed.");
    fixture.all_on();
    let rows = fixture.json(&["list"], 0);
    let shown = rows.to_string();
    let rows = rows["features"].as_array().unwrap();
    assert!(rows.iter().all(|row| row["state"] == "on"), "{shown}");
    for private in ["private", "token", "secret", "https", "/fake"] {
        assert!(!shown.contains(private));
    }
    assert_eq!(rows[1]["detail"], "On for 192.168.1.1, 10.0.0.1.");
    assert_eq!(rows[4]["detail"], "The ASB Pi extension is installed.");
    assert_eq!(rows[6]["detail"], "1 machine.");
    assert_eq!(rows[7]["detail"], "2 accounts paired.");
    fixture.fake.save("connector", &json!({ "schema": 1, "deviceId": "a", "token": "private" }));
    let mut apps = all_apps();
    apps["codex"].as_array_mut().unwrap().push(json!({ "plugin": { "installed": false } }));
    apps["agy"] = json!({ "detected": true });
    fixture.fake.bridge.state.replace(apps);
    fixture.set_hooks("installed (questions only)", "not found", "changed");
    let partial = fixture.rows();
    assert_eq!(column(&partial[..4], "state"), json!(["partial", "on", "partial", "partial"]));
    assert_eq!(partial[0]["detail"], "Installed for Claude Code and OpenCode. Not installed for Codex.");
    assert_eq!(partial[7]["detail"], "1 account paired.");
    let mut apps = no_apps();
    apps["claude"] = json!({ "detected": true, "skill": "missing" });
    fixture.fake.bridge.state.replace(apps);
    fixture.set_hooks("not installed", "not found", "not installed");
    assert_eq!(fixture.fake.features(&[]), 0);
    let out = fixture.fake.take_out();
    assert_eq!(out.len(), 8);
    for line in [&out[0], &out[2], &out[3]] {
        assert!(line.contains(": off."), "{line}");
    }
    // A list changes nothing: an invalid group.json stays where it is.
    fixture.fake.save("group", &json!({ "schema": 1 }));
    let before = fixture.fake.files();
    assert_eq!(fixture.rows()[6]["detail"], "group.json is not valid.");
    assert_eq!(fixture.fake.files(), before);
}

#[test]
fn the_list_reads_the_bridge_state_one_time_and_a_failed_check_is_not_available() {
    let fixture = Fixture::new();
    fixture.make_gemini();
    fixture.fake.bridge.state.replace(json!("made-up status failure"));
    let rows = fixture.rows();
    assert_eq!(fixture.fake.bridge.status_calls.get(), 1);
    for (row, name) in [(0, "ASB Bridge"), (3, "Antigravity CLI sessions"), (4, "Pi sessions")] {
        let found = (&rows[row]["state"], &rows[row]["detail"]);
        assert_eq!(found, (&json!("unavailable"), &json!(format!("Cannot check {name}."))));
    }
}

#[test]
fn features_validates_all_ids_before_changes_and_continues_after_a_failure() {
    let fixture = Fixture::new();
    let before = fixture.fake.files();
    for args in [
        &["add"][..],
        &["remove"],
        &["add", "phone", "bad"],
        &["list", "phone"],
        &["--json", "--json"],
        &["bad"],
        &["bad", "phone"],
        &["remove", "", "--json"],
    ] {
        assert_eq!(fixture.fake.features(args), 2, "{args:?}");
        assert_eq!(fixture.fake.err.take(), [USAGE]);
    }
    assert!(fixture.fake.out.borrow().is_empty() && fixture.fake.bridge.calls.borrow().is_empty());
    assert_eq!(fixture.fake.files(), before);
    let results = fixture.results(&["add", "phone", "bridge", "group", "connector"], 1);
    assert_eq!(column(&results, "result"), json!(["failed", "unavailable", "manual", "manual"]));
    assert_eq!(results[0]["detail"], "ASB is not running. Start it: asb engine start.");
    assert_eq!(results[3]["detail"], "Open Preferences > AI accounts, or run: asb connector pair --title <title>.");
}

#[test]
fn setup_never_removes_an_existing_feature_and_adds_only_the_selected_hooks() {
    let mut fixture = Fixture::new();
    fixture.all_on();
    running(&mut fixture);
    for args in [&["--yes"][..], &["--add", "bridge"]] {
        assert!(fixture.set_up(args).is_empty());
    }
    let calls = fixture.set_up(&["--add", "phone-answers,agy-sessions,group,connector"]);
    assert_eq!(calls, ["claude install", "codex install", "agy install"]);
    assert_eq!(fixture.fake.steps.take(), ["doctor", "service"].repeat(3));
    let out = fixture.fake.take_out().join("\n");
    assert!(out.contains("Machine group: On a machine"));
    assert!(out.contains("AI accounts: Open Preferences > AI accounts, or run: asb connector pair --title <title>."));
    fixture.set_hooks("installed", "not found", "installed");
    fixture.fake.hook_calls.take();
    let results = fixture.results(&["remove", "phone-answers", "agy-sessions", "bridge", "group", "connector"], 0);
    assert_eq!(column(&results, "result"), json!(["done", "done", "done", "manual", "manual"]));
    assert_eq!(fixture.fake.hook_calls.take(), ["claude remove", "agy remove"]);
    assert_eq!(fixture.fake.bridge.calls.take(), ["uninstall agy", r#"uninstall [["/fake"],"/claude",true,"/open"]"#]);
}

#[test]
fn phone_removal_keeps_paired_devices_and_uses_network_disable() {
    let engine = Engine::new(replies());
    engine.reply("GET /api/service", 200, json!({ "service": true, "pid": std::process::id() }));
    let folder = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(folder.path().to_str().unwrap());
    fake.env.insert("XDG_RUNTIME_DIR".to_owned(), engine.env["XDG_RUNTIME_DIR"].clone());
    let file = fake.path("config/asb/phone-devices.json");
    fs::write(&file, "[\"paired\"]\n").unwrap();
    assert_eq!(fake.features(&["remove", "phone"]), 0);
    assert_eq!(fake.take_out().last().unwrap(), "Phone access: Phone access is off. Paired phones are kept.");
    assert_eq!(fs::read_to_string(&file).unwrap(), "[\"paired\"]\n");
    let last = engine.take_records().pop().unwrap();
    assert_eq!((&last[0], &last[2]["enabled"]), (&json!("POST /api/phone/settings"), &json!(false)));
}

/// `asb-group.test.mjs:266`
#[test]
fn features_add_phone_keeps_saved_listed_addresses_and_remove_uses_the_network_disable_request() {
    let engine = Engine::new(replies());
    engine.reply("GET /api/service", 200, json!({ "service": true, "pid": std::process::id() }));
    let mut state = phone();
    state["enabled"] = json!(false);
    state["bindAddresses"] = json!(["10.147.0.1"]);
    engine.reply("GET /api/phone", 200, state);
    let folder = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(folder.path().to_str().unwrap());
    fake.env.insert("XDG_RUNTIME_DIR".to_owned(), engine.env["XDG_RUNTIME_DIR"].clone());
    fake.use_engine_of(&engine.env);
    for (action, is_enabled) in [("add", true), ("remove", false)] {
        assert_eq!(fake.features(&[action, "phone", "--json"]), 0);
        let out = fake.take_out();
        assert_eq!(out.len(), 1);
        let result: Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!(result["results"][0]["result"], "done");
        let last = engine.take_records().pop().unwrap();
        assert_eq!(last[2], json!({ "enabled": is_enabled, "bindAddresses": ["10.147.0.1"], "port": 4630 }));
    }
}

#[test]
fn a_phone_json_with_an_entry_that_has_no_text_stops_each_change_before_the_first_request() {
    const DETAIL: &str = "Cannot convert object to primitive value";
    let engine = Engine::new(replies());
    engine.reply("GET /api/service", 200, json!({ "service": true, "pid": std::process::id() }));
    let mut fixture = Fixture::new();
    fixture.fake.env.insert("XDG_RUNTIME_DIR".to_owned(), engine.env["XDG_RUNTIME_DIR"].clone());
    fixture.fake.use_engine_of(&engine.env);
    let save = |fixture: &Fixture, addresses: Value| {
        fixture.fake.save("phone", &json!({ "enabled": true, "bindAddresses": addresses }));
    };
    for addresses in [
        json!([{ "toString": 1 }]),
        json!(["10.1.2.3", { "toString": "" }]),
        json!(["10.1.2.3", { "toString": null, "valueOf": null }]),
    ] {
        save(&fixture, addresses);
        let row = &fixture.rows()[1];
        assert_eq!((&row["state"], &row["detail"]), (&json!("unavailable"), &json!("Cannot check Phone access.")));
        for action in ["add", "remove"] {
            let result = &fixture.results(&[action, "phone"], 1)[0];
            assert_eq!((&result["result"], &result["detail"]), (&json!("failed"), &json!(DETAIL)), "{action}");
        }
        assert_eq!(fixture.fake.setup(&["--yes", "--add", "phone"], &mut &b""[..]), 1);
        assert!(fixture.fake.take_out().contains(&format!("Phone access: {DETAIL}")));
        let error = fixture.fake.err.take().join("\n");
        assert!(error.starts_with("asb setup: Some features are not set up: phone."), "{error}");
    }
    assert!(engine.take_records().iter().all(|record| record[0] == "GET /api/service"));
    // 1.26.0 stops at the first entry that is no address.
    save(&fixture, json!(["x", { "toString": 1 }]));
    assert_eq!(fixture.rows()[1]["state"], "off");
}

/// The value that `gsettings` gets is a test of the panel functions (3E1).
#[test]
fn panel_preserves_a_user_folder_and_other_enabled_extensions() {
    let fixture = Fixture::new();
    let extension = fixture.fake.path("data/gnome-shell/extensions").join(PANEL_UUID);
    fs::create_dir_all(&extension).unwrap();
    fs::write(extension.join("mine"), "keep").unwrap();
    for action in ["add", "remove"] {
        assert_eq!(fixture.results(&[action, "panel"], 0)[0]["result"], "done");
        assert_eq!(fs::read_to_string(extension.join("mine")).unwrap(), "keep");
    }
    assert_eq!(fixture.results(&["remove", "panel"], 0)[0]["result"], "unchanged");
    assert_eq!(fixture.fake.panel_calls.take(), ["enable", "disable"]);
    assert_eq!(*fixture.fake.extensions.borrow(), Some(vec!["other".to_owned()]));
}

#[test]
fn the_panel_link_goes_below_the_home_without_a_data_folder_and_a_dangling_one_stays() {
    let mut fixture = Fixture::new();
    // As empty as a variable that is not there.
    fixture.fake.env.insert("XDG_DATA_HOME".to_owned(), String::new());
    let link = fixture.fake.path(".local/share/gnome-shell/extensions").join(PANEL_UUID);
    assert_eq!(fixture.results(&["add", "panel"], 0)[0]["result"], "done");
    assert_eq!(fs::read_link(&link).unwrap().to_str(), Some(&*format!("{ROOT}/gnome-shell")));
    // The target is not there, so the link has no `exists`, and the second link gives EEXIST.
    let again = &fixture.results(&["add", "panel"], 0)[0];
    assert_eq!(again["result"], "unchanged");
    fixture.fake.env.shift_remove("HOME");
    let error = r#"The "path" argument must be of type string. Received undefined"#;
    assert_eq!(fixture.results(&["add", "panel"], 1)[0]["detail"], error);
}

#[test]
fn panel_on_windows_is_unavailable_without_running_commands() {
    let mut fixture = Fixture::new();
    fixture.fake.platform = Platform::Windows;
    let results = fixture.results(&["add", "panel"], 1);
    assert_eq!(
        json!(results),
        json!([{ "id": "panel", "result": "unavailable", "detail": "Needs GNOME Shell 45 or later." }])
    );
    assert!(fixture.fake.panel_calls.take().is_empty() && fixture.fake.program_calls.lock().unwrap().is_empty());
}

#[test]
fn agy_sessions_count_the_hook_and_linux_bridge_separately() {
    let mut fixture = Fixture::new();
    fixture.make_gemini();
    for is_registered in [false, true] {
        fixture.fake.bridge.state.borrow_mut()["agy"]["registered"] = json!(is_registered);
        for (hook, is_installed) in [("not installed", false), ("installed", true)] {
            fixture.set_hooks("not found", "not found", hook);
            let rows = fixture.rows();
            let state = match (is_installed, is_registered) {
                (true, true) => "on",
                (false, false) => "off",
                _ => "partial",
            };
            assert_eq!(rows[3]["state"], state);
            assert!(!rows[0]["detail"].as_str().unwrap().contains("agy"));
        }
    }
    running(&mut fixture);
    fixture.set_hooks("not found", "not found", "not installed");
    assert_eq!(fixture.set_up(&["--yes"]), ["agy install"]);
}

fn agy_default(args: &[&str]) {
    let mut fixture = Fixture::new();
    running(&mut fixture);
    assert!(fixture.set_up(args).is_empty());
    fixture.make_gemini();
    assert_eq!(fixture.set_up(args), ["agy install", "install agy"]);
    let out = fixture.fake.take_out();
    let has = |line: &str| out.iter().any(|item| item == line);
    assert!(!args.is_empty() || has("  4. Antigravity CLI sessions (off, picked by default)"), "{out:?}");
    assert!(has("Turned on: Antigravity CLI sessions (agy found). To turn it off: asb features remove agy-sessions."));
    fixture.results(&["remove", "agy-sessions"], 0);
    let file = fixture.fake.path("config/asb/features.json");
    assert_eq!(fixture.features_json(), json!({ "version": 1, "off": ["agy-sessions"] }));
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(fixture.set_up(args).is_empty());
    assert!(!fixture.fake.take_out().iter().any(|line| line.contains("picked by default")));
    fixture.results(&["add", "agy-sessions"], 0);
    assert_eq!(fixture.features_json()["off"], json!([]));
    for invalid in ["{", r#"{"version":1,"off":[true]}"#, r#"{"version":2,"off":[]}"#] {
        fs::write(&file, invalid).unwrap();
        assert!(fixture.set_up(args).is_empty());
        let warnings = fixture.fake.take_out();
        let warnings = warnings.iter().filter(|line| line.starts_with("Warning: ") && line.contains("features.json"));
        assert_eq!(warnings.count(), 1);
        assert_eq!(fs::read_to_string(&file).unwrap(), invalid);
    }
}

#[test]
fn setup_interactive_picks_agy_by_default_and_respects_remove_and_add() {
    agy_default(&[]);
}

#[test]
fn setup_yes_picks_agy_by_default_and_respects_remove_and_add() {
    agy_default(&["--yes"]);
}

#[test]
fn a_failed_agy_default_warns_without_failing_setup() {
    let mut fixture = Fixture::new();
    running(&mut fixture);
    fixture.make_gemini();
    fixture.fake.bridge.results = json!({ "agy": "no bun" });
    fixture.set_up(&["--yes"]);
    assert!(fixture.fake.take_out().contains(&"Warning: Antigravity CLI sessions: no bun".to_owned()));
}

#[test]
fn default_features_skip_root_before_checking_agy() {
    let mut fixture = Fixture::new();
    fixture.make_gemini();
    fixture.fake.uid = Some(0);
    let before = fixture.fake.files();
    fixture.fake.with(|context| add_default_features(&context, &[], false)).unwrap();
    assert!(fixture.fake.hook_calls.take().is_empty() && fixture.fake.bridge.calls.take().is_empty());
    assert_eq!(fixture.fake.files(), before);
    assert_eq!(
        fixture.fake.take_out(),
        ["Skipped default features: running as root. Run asb setup --yes as your user to add them."]
    );
}

#[test]
fn default_features_add_agy_on_linux_and_on_windows() {
    for (platform, uid) in [(Platform::Linux, Some(1000)), (Platform::Windows, None)] {
        let mut fixture = Fixture::new();
        fixture.make_gemini();
        (fixture.fake.platform, fixture.fake.uid) = (platform, uid);
        fixture.fake.with(|context| add_default_features(&context, &[], false)).unwrap();
        assert_eq!(fixture.fake.hook_calls.take(), ["agy install"]);
        assert_eq!(!fixture.fake.bridge.calls.take().is_empty(), platform == Platform::Linux);
    }
}

/// `makeContext` is a part of `add` in the port.
#[test]
fn global_postinstall_warns_and_exits_0_when_a_step_fails() {
    let env = |global: &str| {
        let env = [("npm_config_global", global), ("ASB_INSTALLED_LAUNCHER", "/other/asb")];
        env.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<Env>()
    };
    let warnings = RefCell::new(Vec::new());
    let warn = |line: &str| warnings.borrow_mut().push(line.to_owned());
    let add = |env: &Env| {
        assert_eq!(env["ASB_INSTALLED_LAUNCHER"], "");
        Err(io::Error::other("add failed"))
    };
    assert_eq!(run_postinstall(&env("true"), &add, &warn), 0);
    assert_eq!(warnings.take(), ["Warning: ASB default features: add failed"]);
    for global in ["false", "", "TRUE"] {
        assert_eq!(run_postinstall(&env(global), &add, &warn), 0);
    }
    assert!(warnings.take().is_empty());
}

#[test]
fn pi_sessions_are_not_available_without_pi_on_by_default_named_once_by_an_update_and_an_explicit_off_stays() {
    let mut fixture = Fixture::new();
    running(&mut fixture);
    fixture.fake.bridge.keeps_pi = true;
    let set_pi = |fixture: &Fixture, is_detected: bool, extension: &str| {
        let directory = "/home/test/.pi/agent/extensions/asb-bridge";
        fixture.fake.bridge.state.borrow_mut()["pi"] =
            json!({ "detected": is_detected, "extension": extension, "directory": directory });
    };
    // No pi on PATH: not available, and no default changes anything.
    set_pi(&fixture, false, "missing");
    assert!(fixture.set_up(&["--yes"]).is_empty());
    assert_eq!(
        json!(fixture.results(&["add", "pi-sessions"], 1)),
        json!([{ "id": "pi-sessions", "result": "unavailable", "detail": "Pi is not installed." }])
    );
    // pi found: setup adds it by default.
    set_pi(&fixture, true, "missing");
    assert_eq!(fixture.set_up(&["--yes"]), ["install pi"]);
    let turned_on = "Turned on: Pi sessions (pi found). To turn it off: asb features remove pi-sessions.";
    assert!(fixture.fake.take_out().iter().any(|line| line == turned_on));
    assert_eq!(fixture.rows()[4]["state"], "on");
    // An update adds a missing extension and names its folder once; a current one prints nothing.
    set_pi(&fixture, true, "missing");
    fixture.fake.bridge.calls.take();
    fixture.update();
    fixture.update();
    assert_eq!(
        fixture.fake.take_out(),
        [
            "ASB added its Pi extension to /home/test/.pi/agent/extensions/asb-bridge. To turn it off: asb features remove pi-sessions"
        ]
    );
    assert_eq!(fixture.fake.bridge.calls.take(), ["install pi"]);
    // An old one is replaced without a line.
    set_pi(&fixture, true, "old");
    fixture.update();
    assert_eq!((fixture.fake.take_out(), fixture.fake.bridge.calls.take().len()), (Vec::new(), 1));
    // remove is remembered: setup and updates do not add it again.
    assert_eq!(fixture.results(&["remove", "pi-sessions"], 0)[0]["result"], "done");
    assert_eq!(fixture.fake.bridge.calls.take(), ["uninstall pi"]);
    assert_eq!(fixture.features_json(), json!({ "version": 1, "off": ["pi-sessions"] }));
    assert!(fixture.set_up(&["--yes"]).is_empty());
    fixture.update();
    assert!(fixture.fake.bridge.calls.take().is_empty());
    // add clears the mark and installs; the next step is to start a new session.
    let added = &fixture.results(&["add", "pi-sessions"], 0)[0];
    assert_eq!((&added["result"], &added["detail"]), (&json!("done"), &json!("Start new Pi sessions to use it.")));
    assert_eq!(fixture.features_json()["off"], json!([]));
    assert_eq!(fixture.results(&["add", "pi-sessions"], 0)[0]["result"], "unchanged");
    // Root: no default at all.
    set_pi(&fixture, true, "missing");
    fixture.fake.bridge.calls.take();
    fixture.fake.uid = Some(0);
    fixture.update();
    assert!(fixture.fake.bridge.calls.take().is_empty());
}

#[test]
fn setup_and_updates_install_an_asb_mcode_hook_again_when_it_is_not_current_and_leave_other_users_alone() {
    let fixture = Fixture::new();
    let file = fixture.fake.path(".minimax/hooks.json");
    let name = file.to_str().unwrap();
    let state = || mcode_hook_status(name, "", Platform::Linux);
    // No ASB mcode hook: nothing is written.
    fixture.update();
    assert!(!fixture.fake.path(".minimax").exists());
    // An ASB hook from an older ASB: no top-level enabled, so mcode ran none of it.
    fs::create_dir(fixture.fake.path(".minimax")).unwrap();
    let own = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "made-up-notify" }] });
    fs::write(&file, json!({ "description": "made-up", "hooks": { "Stop": [own] } }).to_string()).unwrap();
    let launcher = "/opt/made-up/bin/asb";
    let installed = change_mcode_hook(HookAction::Install, name, launcher, Platform::Linux, &|_| Ok(()));
    assert_eq!(installed, "installed");
    let read = || serde_json::from_str::<Value>(&fs::read_to_string(&file).unwrap()).unwrap();
    let mut old = read();
    old.as_object_mut().unwrap().shift_remove("enabled");
    fs::write(&file, old.to_string()).unwrap();
    assert_eq!(state(), "changed");
    fixture.update();
    fixture.update();
    assert_eq!(fixture.fake.take_out(), ["Updated the ASB mcode hook. Start new mcode sessions to use it."]);
    let mut current = read();
    assert_eq!((&current["description"], &current["enabled"]), (&json!("made-up"), &json!(true)));
    assert_eq!(current["hooks"]["Stop"][0], own);
    assert_eq!(state(), "installed");
    // The package has no wrapper of an install, so the hook starts its launcher.
    assert!(current.to_string().contains(&format!("'{ROOT}/scripts/asb' agent mcode-hook Stop")));
    assert!(fixture.fake.path(".minimax/hooks.json.asb-backup").exists());
    // An explicit enabled: false is the user's choice: an update leaves the file and says how to turn the hook on.
    current["enabled"] = json!(false);
    let bytes = current.to_string();
    fs::write(&file, &bytes).unwrap();
    fixture.update();
    assert_eq!(
        fixture.fake.take_out(),
        ["The mcode hooks file has enabled: false, so mcode runs no ASB hook. Run: asb agent mcode-hook install"]
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), bytes);
}

/// `windows-phone-hooks.test.mjs:125`, with the real agy hook command.
#[test]
fn windows_agy_sessions_default_state_and_removal_use_only_the_hook() {
    let mut fixture = Fixture::new();
    fixture.fake.hooks.replace(None);
    fixture.fake.platform = Platform::Windows;
    fixture.fake.uid = None;
    let home = fixture.fake.home();
    fixture.fake.env.insert("APPDATA".to_owned(), format!("{home}/AppData/Roaming"));
    fixture.fake.env.insert("LOCALAPPDATA".to_owned(), format!("{home}/AppData/Local"));
    fs::create_dir_all(fixture.fake.path("AppData/Roaming/npm")).unwrap();
    fixture.fake.env.insert("ASB_INSTALLED_LAUNCHER".to_owned(), r"C:\npm\asb.cmd".to_owned());
    fixture.make_gemini();
    let state = |context: &FeatureContext| {
        list_features(context).iter().find(|row| row.feature.id == FeatureId::AgySessions).unwrap().state
    };
    fixture.fake.with(|context| {
        let agy = [Feature::of("agy-sessions").unwrap()];
        assert_eq!(state(&context), State::Off);
        add_default_features(&context, &[], false).unwrap();
        assert_eq!(state(&context), State::On);
        let removed = block_on(change_features(&agy, Action::Remove, &context, &PhoneSetup::default()));
        assert_eq!(removed[0].1.outcome, Outcome::Done);
        add_default_features(&context, &[], false).unwrap();
        assert_eq!(state(&context), State::Off);
    });
    assert!(fixture.fake.bridge.calls.take().is_empty());
}

/// `platform-paths.test.mjs:231`; the port has no Node.js check.
#[test]
fn setup_prints_a_firewall_rule_with_all_selected_addresses_in_one_value() {
    let addresses = ["192.168.1.24", "10.147.20.1"].map(str::to_owned);
    assert_eq!(
        firewall_command(&addresses, "4630", r"C:\Program Files\nodejs\node.exe"),
        "New-NetFirewallRule -DisplayName \"ASB engine\" -Direction Inbound -Action Allow -Protocol TCP -LocalPort 4630 \
         -LocalAddress 192.168.1.24,10.147.20.1 -Program \"C:\\Program Files\\nodejs\\node.exe\""
    );
}

#[test]
fn invalid_off_lists_preserve_the_original_bytes_and_unknown_ids_keep_their_order() {
    let fixture = Fixture::new();
    fixture.make_gemini();
    let file = fixture.fake.path("config/asb/features.json");
    for bytes in [
        b"{\"version\":1,\"off\":[\"\xff\"]}".as_slice(),
        br#"{"version":1,"off":["\ud800"]}"#,
        br#"{"version":1,"off":["\ud83d\ude00"]}"#,
    ] {
        fs::write(&file, bytes).unwrap();
        assert_eq!(fixture.results(&["remove", "agy-sessions"], 1)[0]["result"], "failed");
        assert_eq!(fs::read(&file).unwrap(), bytes);
        assert!(fixture.fake.hook_calls.borrow().is_empty());
    }
    fs::write(&file, r#"{"version":1.0,"off":["z-1","agy-sessions","a","z-1"]}"#).unwrap();
    fixture.results(&["add", "agy-sessions"], 0);
    assert_eq!(fixture.features_json()["off"], json!(["z-1", "a"]));
}

#[test]
fn phone_answers_is_a_default_feature_that_respects_remove_and_add_in_features_json() {
    let mut fixture = Fixture::new();
    running(&mut fixture);
    fixture.set_hooks("not installed", "not installed", "not found");
    assert_eq!(fixture.set_up(&["--yes"]), ["claude install", "codex install"]);
    let out = fixture.fake.take_out();
    assert!(
        out.iter().any(|line| line
            == "Turned on: Phone answers and approvals (claude found). To turn it off: asb features remove phone-answers."),
        "{out:?}"
    );
    fixture.results(&["remove", "phone-answers"], 0);
    let file = fixture.fake.path("config/asb/features.json");
    assert_eq!(fixture.features_json(), json!({ "version": 1, "off": ["phone-answers"] }));
    // Subsequent default-feature setup skips phone-answers while it is remembered off.
    assert!(fixture.set_up(&["--yes"]).is_empty());
    fixture.results(&["add", "phone-answers"], 0);
    assert_eq!(fixture.features_json()["off"], json!([]));
    // Corrupt features.json blocks add/remove and warns without overwriting.
    fs::write(&file, "{").unwrap();
    assert_eq!(fixture.results(&["add", "phone-answers"], 1)[0]["result"], "failed");
    assert_eq!(fs::read_to_string(&file).unwrap(), "{");
}
