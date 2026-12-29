//! The `asb setup` tests of `test/asb-group.test.mjs`.

use std::io::{self, Read};

use asb::doctor::{Check, Report};
use asb_core::platform::Platform;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::engine::{Engine, Replies};
use super::fake::{Fake, NODE_DETAIL, PANEL_UUID, PROGRAM, linux_report, no_apps, report};

const DOCTOR_LINES: [&str; 4] = [
    "ASB doctor: Test Linux, family debian",
    "",
    "Engine",
    "  ok       Node.js 24.0.0 (/usr/bin/node), built-in SQLite",
];
const WINDOWS_NODE: &str = r"Node.js 24.0.0 (C:\Program Files\nodejs\node.exe), built-in SQLite";
const WINDOWS_PYGOBJECT: &str = r"PyGObject 3.50.0 (Python 3.12.7, C:\msys64\ucrt64\bin\python.exe)";
const NO_APPS_LINE: &str = "ASB did not find Codex, Claude Code, or OpenCode on this PC. To install ASB Bridge later, run: asb setup --only bridge";
const GROUP_HINT: &str = "On a machine in the group: asb group invite. Here: asb group join '<link>' --name <name>.";
const BOARD_ONLY: &str = "To add ASB Bridge later, run: asb setup --only bridge";
const BRIDGE_ONLY: &str = "The board is not set up. To add it, run: asb setup --only board";
const BRIDGE_FAILURE: &str =
    "asb setup: ASB Bridge is not installed for every app. Fix the warnings above, then run asb setup --only bridge.";
const EXISTING_BRIDGE: &str = "Setup does not change an existing ASB Bridge. To see its state, run: asb bridge status";
const LATER: &str = "To add features later, run asb features add <id>, or open Preferences > Features.";
const PROMPT: &str = "Enter numbers, or press Enter for no other features: ";
const FEATURE_LINES: [&str; 10] = [
    "ASB is set up: the board lists and opens your sessions.",
    "Some features are on by default. Add other features?",
    "  1. ASB Bridge (not available)",
    "  2. Phone access (off)",
    "  3. Phone answers and approvals (not available)",
    "  4. Antigravity CLI sessions (not available)",
    "  5. Pi sessions (not available)",
    "  6. GNOME top bar (not available)",
    "  7. Machine group (off)",
    "  8. AI accounts (off)",
];
const CODEX_NEXT: &str = "Next: open Codex, go to Plugins > ASB Bridge, and trust both hooks. Then restart Codex.";
const CODEX_GUIDE: &str = "Use $bridge in Codex when you want the usage guide.";
const OPENCODE_NEXT: &str =
    "OpenCode loads the plugin by itself. A session shows to other agents after it runs a turn.";
const UPGRADE_NEXT: &str = "After an ASB upgrade, run the install command again with the same targets.";
const NETWORK_IS_ON: &str = "Network access is on, port 4630: 192.168.1.10 (lan).";
const CANNOT_RUN: &str =
    "asb setup: The ASB engine cannot run on this system. Install the missing packages, then run asb setup again.";
const USAGE: &str = "Usage: asb setup [--yes] [--add <id>[,<id>...]]... [--address <address>]... | --only board|bridge [--yes] [--address <address>]... (--address adds phone)";

pub fn phone() -> Value {
    json!({ "enabled": true, "bindAddresses": ["192.168.1.10", "10.9.9.9"], "port": 4630, "error": "",
        "addresses": [{ "address": "192.168.1.10", "interface": "wlan0", "kind": "lan" },
            { "address": "10.147.0.1", "interface": "ztabc", "kind": "zerotier" }],
        "listening": [{ "kind": "lan", "address": "192.168.1.10" }] })
}

pub fn replies() -> Replies {
    let routes = ["GET /api/phone", "POST /api/phone/settings"];
    routes.into_iter().map(|route| (route.to_owned(), (200, phone()))).collect()
}

fn windows_report(engine: &'static str, window: &'static str, advice: &[&str]) -> Report {
    let check = |id, group, status, detail: &str| Check { id, group, status, detail: detail.to_owned() };
    let library = if window == "ok" { WINDOWS_PYGOBJECT } else { "PyGObject" };
    let checks = vec![check("node", "Engine", engine, WINDOWS_NODE), check("gi", "Window", window, library)];
    report("Windows 10 Pro", "windows", checks, advice)
}

fn windows_lines() -> Vec<String> {
    let lines = ["ASB doctor: Windows 10 Pro, family windows", "", "Engine"].map(str::to_owned);
    let rows = [format!("  ok       {WINDOWS_NODE}"), "Window".to_owned(), format!("  ok       {WINDOWS_PYGOBJECT}")];
    lines.into_iter().chain(rows).collect()
}

struct State {
    engine: Engine,
    folder: TempDir,
}

/// How a setup ended.
struct Ran {
    code: i32,
    /// Without the lines of the doctor.
    out: Vec<String>,
    all: Vec<String>,
    err: Vec<String>,
    prompts: Vec<String>,
    fake: Fake,
}

impl State {
    fn new() -> Self {
        Self { engine: Engine::new(replies()), folder: tempfile::tempdir().unwrap() }
    }

    fn fake(&self) -> Fake {
        let folder = tempfile::tempdir_in(self.folder.path()).unwrap().keep();
        let mut fake = Fake::new(folder.to_str().unwrap());
        fake.use_engine_of(&self.engine.env);
        fake
    }

    fn windows(&self) -> Fake {
        Fake { platform: Platform::Windows, uid: None, report: windows_report("ok", "ok", &[]), ..self.fake() }
    }

    fn run(&self, args: &[&str], answer: &str) -> Ran {
        run(self.fake(), args, &mut answer.as_bytes())
    }

    fn posts(&self) -> Vec<Value> {
        let records = self.engine.take_records().into_iter();
        records.filter(|record| record[0].as_str().unwrap().starts_with("POST")).map(|[_, _, body]| body).collect()
    }
}

fn run(fake: Fake, args: &[&str], input: &mut dyn Read) -> Ran {
    let code = fake.setup(args, input);
    let all = fake.take_out();
    let has_doctor = fake.steps.borrow().contains(&"doctor");
    let doctor = if fake.platform.is_windows() { 6 } else { DOCTOR_LINES.len() };
    let out = if has_doctor { all.iter().skip(doctor).cloned().collect() } else { all.clone() };
    Ran { code, out, all, err: fake.err.take(), prompts: fake.prompts.take(), fake }
}

#[test]
fn asb_setup_step_0_prints_the_doctor_output_on_linux_and_windows_and_stops_when_the_engine_cannot_run() {
    let state = State::new();
    let failed = run(Fake { report: linux_report("missing"), ..state.fake() }, &["--yes"], &mut io::empty());
    assert_eq!((failed.code, failed.fake.steps.take()), (1, vec!["doctor"]));
    assert_eq!(failed.all[..3], DOCTOR_LINES[..3]);
    assert_eq!(failed.all[3..], [format!("  missing  {NODE_DETAIL}")]);
    assert_eq!(failed.err, [CANNOT_RUN]);
    let fake = Fake { report: windows_report("old", "ok", &[]), ..state.windows() };
    let windows = run(fake, &["--yes"], &mut io::empty());
    assert_eq!((windows.code, windows.fake.steps.take()), (1, vec!["doctor"]));
    let mut lines = windows_lines();
    lines[3] = format!("  old      {WINDOWS_NODE}");
    assert_eq!((windows.all, windows.err), (lines, failed.err));
    assert!(state.posts().is_empty());
}

#[test]
fn asb_setup_on_windows_prints_the_doctor_lines_for_a_missing_board_and_goes_on() {
    let state = State::new();
    let advice = ["Install MSYS2 and the board packages:", "  winget install --id MSYS2.MSYS2 -e"];
    let fake = Fake { report: windows_report("ok", "missing", &advice), ..state.windows() };
    let result = run(fake, &["--yes", "--add", "phone"], &mut io::empty());
    assert_eq!(result.code, 0, "{:?}", result.err);
    assert_eq!(result.fake.steps.take(), ["doctor", "engine"]);
    assert_eq!(result.all[..5], windows_lines()[..5]);
    assert_eq!(result.all[5..10], ["  missing  PyGObject", "", advice[0], advice[1], NETWORK_IS_ON]);
    assert_eq!(state.posts().len(), 1);
}

#[test]
fn asb_setup_installs_the_autostart_turns_on_the_chosen_addresses_and_prints_the_next_steps() {
    let state = State::new();
    let mut off = phone();
    (off["enabled"], off["bindAddresses"]) = (json!(false), json!([]));
    state.engine.reply("GET /api/phone", 200, off);
    let linux = state.run(&["--yes", "--add", "phone"], "");
    assert_eq!(linux.code, 0, "{:?}", linux.err);
    assert_eq!(linux.fake.steps.take(), ["doctor", "service"]);
    assert_eq!(linux.all[..4], DOCTOR_LINES);
    assert_eq!(linux.out, [NETWORK_IS_ON, "Phone access: Phone access is on.", LATER]);
    let chosen = state.run(&["--address", "10.147.0.1", "--address", "192.168.1.10", "--yes"], "");
    assert_eq!(chosen.code, 0);
    let asked = state.run(&["--only", "board"], "2\n");
    assert_eq!(asked.code, 0);
    assert_eq!(
        asked.out[..3],
        [
            "Network addresses on this PC:",
            "  1. 192.168.1.10 (home network, wlan0)",
            "  2. 10.147.0.1 (ZeroTier, ztabc)"
        ]
    );
    assert_eq!(state.run(&["--only", "board"], "").code, 0);
    state.engine.reply("GET /api/phone", 200, phone());
    let windows = run(state.windows(), &["--yes", "--add", "phone"], &mut io::empty());
    assert_eq!((windows.code, windows.fake.steps.take()), (0, vec!["doctor", "engine"]));
    assert_eq!(windows.all[..6], windows_lines());
    assert_eq!(
        windows.out[1..],
        [
            "Run this command in an administrator PowerShell to let other machines and phones reach ASB:",
            &format!(
                "  New-NetFirewallRule -DisplayName \"ASB engine\" -Direction Inbound -Action Allow -Protocol TCP \
                 -LocalPort 4630 -LocalAddress 192.168.1.10 -Program \"{PROGRAM}\""
            ),
            "Windows can already allow asb.exe on private networks; then this rule is not needed.",
            "Phone access: Phone access is on.",
            LATER,
        ]
    );
    let body = |addresses: &[&str]| json!({ "enabled": true, "bindAddresses": addresses, "port": 4630 });
    let expected = [
        body(&["192.168.1.10"]),
        body(&["10.147.0.1", "192.168.1.10"]),
        body(&["10.147.0.1"]),
        body(&["192.168.1.10"]),
        // --yes keeps the saved selection that is on this PC now.
        body(&["192.168.1.10"]),
    ];
    assert_eq!(state.posts(), expected);
    let wrong = state.run(&["--address", "192.168.1.99"], "");
    assert_eq!(wrong.out[0], "Phone access: Choose network addresses on this PC: 192.168.1.10, 10.147.0.1.");
    let error =
        "asb setup: Some features are not set up: phone. Fix the warnings above, then run asb features add phone.";
    assert_eq!((wrong.code, wrong.err), (1, vec![error.to_owned()]));
    let bad_number = state.run(&["--only", "board"], "7\n");
    assert_eq!((bad_number.code, bad_number.err), (1, vec!["asb setup: Enter numbers from 1 to 2.".to_owned()]));
    assert_eq!(state.run(&["--address"], "").code, 2);
    assert!(state.posts().is_empty());
}

#[test]
fn asb_setup_on_linux_prints_the_firewalld_rule_for_the_chosen_addresses_and_runs_only_the_read_only_queries() {
    let state = State::new();
    // A PATH without sudo and doas gives sudo on every host.
    let programs = [("firewall-cmd --state", "running\n"), ("firewall-cmd --get-zone-of-interface=wlan0", "home\n")];
    let programs = programs.map(|(line, stdout)| (line.to_owned(), stdout.to_owned()));
    let args = ["--address", "192.168.1.10", "--address", "10.147.0.1", "--yes"];
    let result = run(Fake { programs: programs.clone().into(), ..state.fake() }, &args, &mut io::empty());
    assert_eq!(result.code, 0, "{:?}", result.err);
    let rule = |address: &str| {
        format!(
            "--add-rich-rule='rule family=\"ipv4\" destination address=\"{address}\" port port=\"4630\" protocol=\"tcp\" accept'"
        )
    };
    assert_eq!(
        result.out,
        [
            NETWORK_IS_ON,
            "Phone access and machine links through firewalld:",
            &format!("  sudo firewall-cmd --permanent --zone=home {}", rule("192.168.1.10")),
            &format!("  sudo firewall-cmd --permanent {}", rule("10.147.0.1")),
            "  sudo firewall-cmd --reload",
            "Phone access: Phone access is on.",
            LATER,
        ]
    );
    let calls = [
        "firewall-cmd --state",
        "firewall-cmd --get-zone-of-interface=wlan0",
        "firewall-cmd --get-zone-of-interface=ztabc",
    ];
    assert_eq!(*result.fake.program_calls.lock().unwrap(), calls);
    assert_eq!(result.fake.reads.take(), <[String; 0]>::default());
    // ufw, and Windows runs no firewall query.
    let fake = Fake { ufw: "ENABLED=yes\n".to_owned(), ..state.fake() };
    let ufw = run(fake, &["--address", "10.147.0.1", "--yes"], &mut io::empty());
    assert_eq!(
        ufw.out[1..3],
        [
            "Phone access and machine links through ufw:",
            "  sudo ufw allow in on ztabc to 10.147.0.1 port 4630 proto tcp"
        ]
    );
    assert_eq!(ufw.fake.reads.take(), ["/etc/ufw/ufw.conf"]);
    let windows =
        run(Fake { programs: programs.into(), ..state.windows() }, &["--yes", "--add", "phone"], &mut io::empty());
    assert_eq!(windows.code, 0);
    assert!(windows.fake.program_calls.lock().unwrap().is_empty());
}

#[test]
fn asb_setup_validates_parts_arguments_before_anything_runs() {
    let state = State::new();
    for args in [
        &["--add"][..],
        &["--add", ""],
        &["--add", "bridge,"],
        &["--add", "unknown"],
        &["--only", "board", "--add", "phone"],
        &["--only"],
        &["--only", "x"],
        &["--only", "board", "--only", "bridge"],
        &["--only", "bridge", "--address", "192.168.1.10"],
        &["--yes", "--yes"],
        &["--unknown"],
        &["--address"],
        &["--address", ""],
        &["--address", "--yes"],
    ] {
        let result = state.run(args, "");
        assert_eq!((result.code, &*result.err), (2, &[USAGE.to_owned()][..]), "{args:?}");
        assert!(result.all.is_empty() && result.prompts.is_empty() && result.fake.steps.take().is_empty());
        assert_eq!(result.fake.bridge.status_calls.get(), 0);
        assert!(result.fake.program_calls.lock().unwrap().is_empty());
    }
    assert!(state.engine.take_records().is_empty());
}

/// An input that fails, or that the test must not read.
struct Failing(&'static str);

impl Read for Failing {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        assert!(!self.0.is_empty(), "--yes must not read input");
        Err(io::Error::other(self.0))
    }
}

#[test]
fn asb_setup_prints_all_features_after_core_setup_and_adds_none_for_empty_input_eof_or_a_failed_read() {
    let state = State::new();
    for input in [&mut io::empty() as &mut dyn Read, &mut &b"\n"[..], &mut Failing("input failed")] {
        let result = run(state.fake(), &[], input);
        assert_eq!(result.code, 0);
        assert_eq!(result.all, [&DOCTOR_LINES[..], &FEATURE_LINES, &[LATER]].concat());
        assert_eq!(result.prompts, [PROMPT]);
        assert_eq!(result.fake.steps.take(), ["doctor", "service"]);
        assert!(result.fake.bridge.calls.take().is_empty());
    }
    assert!(state.engine.take_records().is_empty());
}

#[test]
fn asb_setup_rejects_invalid_numbers_before_adding_any_feature() {
    let state = State::new();
    for answer in ["9", "2 2", "2 x", "0", ",2", "02", "99999999999999999999999"] {
        let result = state.run(&[], answer);
        assert_eq!((result.code, &*result.err), (1, &["asb setup: Enter numbers from 1 to 8.".to_owned()][..]));
        assert!(result.fake.bridge.calls.take().is_empty());
    }
    assert!(state.engine.take_records().is_empty());
}

#[test]
fn asb_setup_yes_only_installs_autostart_and_waits_for_the_engine_when_agy_is_unavailable() {
    let state = State::new();
    let result = run(state.fake(), &["--yes"], &mut Failing(""));
    assert_eq!(result.code, 0);
    assert_eq!(result.fake.bridge.status_calls.get(), 0);
    assert_eq!(result.fake.steps.take(), ["doctor", "service"]);
    assert_eq!(result.all, [&DOCTOR_LINES[..], &[LATER]].concat());
    assert!(result.prompts.is_empty() && result.fake.bridge.calls.take().is_empty());
    assert!(state.engine.take_records().is_empty());
}

#[test]
fn asb_setup_stops_when_the_autostart_fails_or_the_engine_does_not_answer() {
    let state = State::new();
    let failed = run(Fake { install_code: 1, ..state.fake() }, &[], &mut Failing(""));
    assert_eq!((failed.code, failed.err), (1, vec!["asb setup: ASB cannot install its autostart.".to_owned()]));
    let silent = run(Fake { runtime: None, ..state.fake() }, &[], &mut Failing(""));
    let error = "asb setup: The ASB engine does not answer. Check asb engine status.";
    assert_eq!((silent.code, silent.err, silent.out.len()), (1, vec![error.to_owned()], 0));
}

#[test]
fn asb_setup_keeps_the_feature_and_address_answers_in_one_chunk() {
    let state = State::new();
    let result = state.run(&[], "2\n2\n");
    assert_eq!(result.code, 0, "{:?}", result.err);
    let second = "Turn on network access for which addresses? Enter the numbers [1]: ";
    assert_eq!(result.prompts, [PROMPT, second]);
    let body = json!({ "enabled": true, "bindAddresses": ["10.147.0.1"], "port": 4630 });
    assert_eq!(state.posts(), [body]);
}

/// A terminal gives more text after Ctrl-D, which is no answer: the second question gets its default.
#[test]
fn asb_setup_reads_nothing_after_the_end_of_the_input() {
    struct Terminal(Vec<&'static [u8]>);
    impl Read for Terminal {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.0.remove(0).read(buffer)
        }
    }
    let state = State::new();
    let mut input = Terminal(vec![b"2", b"", b"2\n"]);
    let result = run(state.fake(), &[], &mut input);
    assert_eq!((result.code, result.prompts.len(), input.0.len()), (0, 2, 1), "{:?}", result.err);
    assert_eq!(state.posts(), [json!({ "enabled": true, "bindAddresses": ["192.168.1.10"], "port": 4630 })]);
}

fn with_apps(fake: Fake, codex: Value, claude: Value, opencode: Value) -> Fake {
    let mut apps = no_apps();
    (apps["codex"], apps["claude"], apps["opencode"]) = (codex, claude, opencode);
    fake.bridge.state.replace(apps);
    fake
}

fn codex(home: &str) -> Value {
    json!({ "home": home, "plugin": { "installed": false } })
}

#[test]
fn asb_setup_accepts_1_6_and_repeated_add_lists() {
    let state = State::new();
    for args in [&[][..], &["--add", "bridge,panel", "--add", "panel"]] {
        let none = json!({ "detected": false });
        let mut fake = with_apps(state.fake(), json!([codex("/fake")]), none.clone(), none);
        fake.gnome_shell_major = 46.0;
        fake.extensions.replace(Some(Vec::new()));
        let result = run(fake, args, &mut &b"1 6\n"[..]);
        assert_eq!(result.code, 0);
        assert_eq!(result.fake.bridge.calls.take(), ["install codex /fake"]);
        assert_eq!(result.fake.panel_calls.take(), ["enable"]);
        assert_eq!(*result.fake.extensions.borrow(), Some(vec![PANEL_UUID.to_owned()]));
        assert_eq!(result.prompts.len(), usize::from(args.is_empty()));
        assert_eq!(result.all.last().unwrap(), LATER);
    }
    assert!(state.engine.take_records().is_empty());
}

#[test]
fn asb_setup_installs_only_missing_bridge_targets_in_order_and_prints_separate_next_steps() {
    let state = State::new();
    let one = json!({ "home": "/fake/codex-one", "plugin": { "installed": true }, "warning": "ignored", "bunOnAppServerPath": false });
    let fake = with_apps(
        state.fake(),
        json!([one, codex("/fake/codex-two")]),
        json!({ "detected": true, "home": "/fake/claude", "skill": "missing" }),
        json!({ "detected": true, "config": "/fake/opencode", "plugin": "missing" }),
    );
    let result = run(fake, &["--only", "bridge"], &mut io::empty());
    assert_eq!((result.code, result.err), (0, Vec::new()));
    let installs = ["install codex /fake/codex-two", "install claude /fake/claude", "install opencode /fake/opencode"];
    assert_eq!(result.fake.bridge.calls.take(), installs);
    assert_eq!(
        result.all,
        [
            "Codex /fake/codex-one: already installed",
            "Codex /fake/codex-two: installed",
            "Claude /fake/claude: installed",
            "OpenCode /fake/opencode: installed 1.2.3",
            CODEX_NEXT,
            OPENCODE_NEXT,
            "Use $bridge in Codex and /bridge in Claude Code when you want the usage guide.",
            UPGRADE_NEXT,
            EXISTING_BRIDGE,
            BRIDGE_ONLY,
        ]
    );
    assert!(result.fake.steps.take().is_empty() && state.engine.take_records().is_empty());
}

#[test]
fn asb_setup_bridge_warnings_do_not_stop_other_targets_and_both_endings_precede_failure() {
    let state = State::new();
    for args in [&["--yes", "--add", "bridge"][..], &["--only", "bridge"]] {
        let homes = json!([
            { "home": "/fake/old", "plugin": { "installed": false }, "warning": "old Codex plugin" },
            { "home": "/fake/bun", "plugin": { "installed": false }, "bunOnAppServerPath": false },
            codex("/fake/skip"), codex("/fake/throw"), codex("/fake/good"),
        ]);
        let mut fake = with_apps(
            state.fake(),
            homes,
            json!({ "detected": true, "home": "/fake/claude", "skill": "foreign" }),
            json!({ "detected": true, "config": "/fake/opencode", "plugin": "missing", "warning": "old OpenCode plugin" }),
        );
        fake.bridge.results = json!({ "/fake/throw": "install failed", "skipped": { "/fake/skip": "skipped target" } });
        let result = run(fake, args, &mut io::empty());
        assert_eq!(result.code, 1);
        let installs = ["/fake/skip", "/fake/throw", "/fake/good"].map(|home| format!("install codex {home}"));
        assert_eq!(result.fake.bridge.calls.take(), installs);
        let lines = [
            "Warning: /fake/old: old Codex plugin",
            "Warning: /fake/bun: a running Codex cannot find Bun. Make Bun visible to desktop apps and restart Codex, then run asb setup --only bridge.",
            "Warning: /fake/skip: skipped target",
            "Warning: /fake/throw: install failed",
            "Codex /fake/good: installed",
            "Warning: /fake/claude: skills/bridge is not from ASB. Setup does not change it.",
            "Warning: /fake/opencode: old OpenCode plugin",
            CODEX_NEXT,
            CODEX_GUIDE,
            UPGRADE_NEXT,
        ];
        let (ending, error) = if args.contains(&"--yes") {
            let error = "asb setup: Some features are not set up: bridge. Fix the warnings above, then run asb features add bridge.";
            (&["ASB Bridge: Some apps are not set up.", LATER][..], error)
        } else {
            (&[BRIDGE_ONLY][..], BRIDGE_FAILURE)
        };
        assert_eq!(
            (result.out, result.err),
            ([&lines, ending].concat().iter().map(|line| (*line).to_owned()).collect(), vec![error.to_owned()])
        );
    }
}

#[test]
fn asb_setup_handles_claude_and_opencode_install_failures_and_foreign_opencode_without_changing_them() {
    let state = State::new();
    for plugin in ["foreign", "missing"] {
        let mut fake = with_apps(
            state.fake(),
            json!([codex("/fake/good")]),
            json!({ "detected": true, "home": "/fake/claude", "skill": "missing" }),
            json!({ "detected": true, "config": "/fake/opencode", "plugin": plugin }),
        );
        fake.bridge.results = json!({ "claude": "cannot install", "opencode": "cannot install" });
        let result = run(fake, &["--only", "bridge"], &mut io::empty());
        assert_eq!((result.code, result.err), (1, vec![BRIDGE_FAILURE.to_owned()]));
        let installs = ["install codex /fake/good", "install claude /fake/claude", "install opencode /fake/opencode"];
        assert_eq!(result.fake.bridge.calls.take(), installs[..if plugin == "missing" { 3 } else { 2 }]);
        let warning = if plugin == "foreign" {
            "Warning: /fake/opencode: plugins/asb-bridge is not from ASB. Setup does not change it."
        } else {
            "Warning: /fake/opencode: cannot install"
        };
        let claude = "Warning: /fake/claude: cannot install";
        assert_eq!(
            result.all,
            ["Codex /fake/good: installed", claude, warning, CODEX_NEXT, CODEX_GUIDE, UPGRADE_NEXT, BRIDGE_ONLY]
        );
    }
}

#[test]
fn asb_setup_with_no_detected_apps_does_not_install_a_bridge() {
    let result = State::new().run(&["--only", "bridge"], "");
    assert_eq!((result.code, &*result.all), (0, &[NO_APPS_LINE.to_owned(), BRIDGE_ONLY.to_owned()][..]));
    assert!(result.fake.bridge.calls.take().is_empty());
}

#[test]
fn asb_setup_preserves_all_existing_bridges_including_modified_skills_and_plugins() {
    let state = State::new();
    for skill in ["ok", "modified"] {
        let fake = with_apps(
            state.fake(),
            json!([{ "home": "/fake/codex", "plugin": { "installed": true } }]),
            json!({ "detected": true, "home": "/fake/claude", "skill": skill }),
            json!({ "detected": true, "config": "/fake/opencode", "plugin": skill }),
        );
        let result = run(fake, &["--only", "bridge"], &mut io::empty());
        assert_eq!(result.code, 0);
        assert!(result.fake.bridge.calls.take().is_empty());
        assert_eq!(
            result.all,
            [
                "Codex /fake/codex: already installed",
                "Claude /fake/claude: already installed",
                "OpenCode /fake/opencode: already installed",
                EXISTING_BRIDGE,
                BRIDGE_ONLY,
            ]
        );
    }
}

#[test]
fn asb_setup_reports_a_bridge_status_failure() {
    let state = State::new();
    let fake = state.fake();
    fake.bridge.state.replace(json!("status failed"));
    let result = run(fake, &["--only", "bridge"], &mut io::empty());
    let error = "asb setup: ASB cannot check ASB Bridge: status failed";
    assert_eq!((result.code, result.err, result.all), (1, vec![error.to_owned()], Vec::new()));
    assert!(result.fake.bridge.calls.take().is_empty());
}

/// An input that stays open: a read after its last byte would wait for ever.
struct Open<'a>(&'a [u8]);

impl Read for Open<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        assert!(!self.0.is_empty(), "a read of an input with nothing in it");
        self.0.read(buffer)
    }
}

/// The port has no reader that a caller must close: it reads no more than the answers need.
#[test]
fn asb_setup_closes_the_shared_readline_on_return_and_on_failure_with_input_still_open() {
    let state = State::new();
    for (answer, code) in [("7\n", 0), ("9\n", 1)] {
        assert_eq!(run(state.fake(), &[], &mut Open(answer.as_bytes())).code, code);
    }
}

#[test]
fn asb_setup_board_only_has_no_bridge_calls_and_board_failure_stops_the_bridge() {
    let state = State::new();
    let board = state.run(&["--only", "board", "--yes"], "");
    assert_eq!((board.code, board.fake.bridge.status_calls.get()), (0, 0));
    assert_eq!(board.all[board.all.len() - 2..], [BOARD_ONLY, GROUP_HINT]);
    let failed = run(Fake { report: linux_report("missing"), ..state.fake() }, &["--yes"], &mut io::empty());
    assert_eq!((failed.code, failed.fake.bridge.status_calls.get()), (1, 0));
    assert!(board.fake.bridge.calls.take().is_empty() && failed.fake.bridge.calls.take().is_empty());
}
