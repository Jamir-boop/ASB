//! `test/bridge-coverage.test.mjs`.

use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use asb_core::js::{Lossless, Units};
use asb_core::platform::Platform;
use asb_core::sources::AppSource;
use asb_engine::board::Board;
use asb_engine::coverage::*;
use asb_engine::gateway::PeerReply;
use asb_engine::usage::LocalFuture;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::spawn_local;

use super::*;

const HOME: &str = "/synthetic/home";
const CODEX: &str = "/synthetic/home/.codex";
const CLAUDE: &str = "/synthetic/home/.claude";
const EXTRA: &str = "/synthetic/home/.claude-work";
const LINUX: Platform = Platform::Linux;

fn codex_item(change: Value) -> Value {
    let item = json!({ "home": CODEX, "oldPlugin": false, "skill": "ok", "skillCurrent": true, "bunOnAppServerPath": true,
        "plugin": plugin(json!({})), "hooks": { "session_start": true, "session_end": true } });
    with(&item, change)
}

fn plugin(change: Value) -> Value {
    with(&json!({ "installed": true, "enabled": true, "version": "1.2.0", "versionMatches": true }), change)
}

fn opencode(change: Value) -> Value {
    let status = json!({ "plugin": "ok", "warning": null, "versionMatches": true, "skillCurrent": true, "version": "1.2.0",
        "expectedVersion": "1.2.0", "liveReceiverSessions": ["o1", "o2"] });
    with(&status, change)
}

fn claude_item(home: &str, change: Value) -> Value {
    with(&json!({ "home": home, "skill": "ok", "skillCurrent": true }), change)
}

fn report(change: Value) -> Value {
    let status = json!({ "codex": [codex_item(json!({}))], "claude": { "home": CLAUDE },
        "claudeHomes": [claude_item(CLAUDE, json!({})), claude_item(EXTRA, json!({}))], "opencode": opencode(json!({})),
        "liveReceiverSessions": [], "versions": { "bun": "bun 1.3.0" } });
    with(&status, change)
}

fn codex() -> Value {
    json!({ "id": "codex", "provider": "codex", "enabled": true, "label": "Codex", "dataDir": CODEX })
}
fn claude() -> Value {
    json!({ "id": "claude", "provider": "claude-desktop-code", "enabled": true, "label": "Claude", "projectsDir": format!("{CLAUDE}/projects") })
}
fn work() -> Value {
    json!({ "id": "claude-work", "provider": "claude-desktop-code", "enabled": true, "label": "Work", "projectsDir": format!("{EXTRA}/projects") })
}
fn opencode_source() -> Value {
    json!({ "id": "opencode", "provider": "opencode", "enabled": true, "label": "OpenCode", "dataDir": format!("{HOME}/.local/share/opencode") })
}
fn all_sources() -> Value {
    json!([codex(), claude(), work(), opencode_source()])
}

fn apps_of(status: &Value, list: &Value, threads: &[Value], platform: Platform, home: &str) -> Vec<CoverageApp> {
    let threads: Vec<_> = threads.iter().map(row).collect();
    coverage_apps(&status.clone().into(), &sources(list), &threads, platform, home).unwrap()
}

fn only(status: &Value, source: &Value, threads: &[Value]) -> CoverageApp {
    apps_of(status, &json!([source]), threads, LINUX, HOME).remove(0)
}

#[test]
fn the_bridge_states_are_the_brief_list() {
    assert_eq!(
        BRIDGE_STATES,
        ["ready", "update", "hooks", "off", "nobun", "missing", "conflict", "old-app", "unknown"]
    );
}

#[test]
fn codex_rules_1_to_9_match_in_order() {
    let item = |plugin_change: Value, change: Value| {
        json!([codex_item(with(&json!({ "plugin": plugin(plugin_change) }), change))])
    };
    let none = json!({});
    for (name, list, state) in [
        ("1 no item", json!([]), "missing"),
        (
            "2 old plugin before all others",
            item(json!({ "installed": false }), json!({ "oldPlugin": true, "skill": "foreign" })),
            "conflict",
        ),
        ("3 foreign skill", item(json!({ "installed": false }), json!({ "skill": "foreign" })), "conflict"),
        ("3 modified skill", item(none.clone(), json!({ "skill": "modified" })), "conflict"),
        ("4 no plugin", item(json!({ "installed": false, "enabled": false }), none.clone()), "missing"),
        ("5 disabled", item(json!({ "enabled": false }), json!({ "bunOnAppServerPath": false })), "off"),
        ("6 no bun", item(json!({ "versionMatches": false }), json!({ "bunOnAppServerPath": false })), "nobun"),
        ("6 bun unknown is not nobun", item(none.clone(), json!({ "bunOnAppServerPath": null })), "ready"),
        ("7 old version", item(json!({ "versionMatches": false }), json!({ "hooks": {} })), "update"),
        ("7 old skill", item(none.clone(), json!({ "skillCurrent": false })), "update"),
        ("7 skill current unknown", item(none.clone(), json!({ "skillCurrent": null })), "update"),
        ("8 hooks", item(none.clone(), json!({ "hooks": { "session_start": true, "session_end": false } })), "hooks"),
        ("9 ready", item(none.clone(), none.clone()), "ready"),
    ] {
        let app = only(&report(json!({ "codex": list })), &codex(), &[]);
        assert_eq!((app.state, app.can_install), (state, matches!(state, "missing" | "update")), "{name}");
    }
    let app = only(&report(json!({})), &codex(), &[]);
    let wanted = json!({ "sourceId": "codex", "label": "Codex", "provider": "codex", "state": "ready", "version": "1.2.0", "live": 0,
        "install": { "args": ["--codex-home", CODEX], "env": {} }, "command": "asb bridge install --codex-home ~/.codex", "canInstall": false });
    assert_eq!(text_of(&app.to_json()), wanted.to_string());
    assert_eq!(only(&report(json!({ "codex": [] })), &codex(), &[]).version, Some(Lossless::Null));
}

#[test]
fn claude_rules_1_to_5_match_in_order_for_the_default_and_an_extra_home() {
    for (source, home) in [(claude(), CLAUDE), (work(), EXTRA)] {
        let item = |change: Value| json!({ "claudeHomes": [claude_item(home, change)] });
        for (name, change, state) in [
            ("1 no item", json!({ "claudeHomes": [] }), "unknown"),
            ("1 no list", json!({ "claudeHomes": null }), "unknown"),
            ("2 foreign", item(json!({ "skill": "foreign", "skillCurrent": null })), "conflict"),
            ("2 modified", item(json!({ "skill": "modified", "skillCurrent": null })), "conflict"),
            ("3 missing", item(json!({ "skill": "missing", "skillCurrent": null })), "missing"),
            ("4 old", item(json!({ "skillCurrent": false })), "update"),
            ("5 ready", item(json!({})), "ready"),
        ] {
            let app = only(&report(change), &source, &[]);
            let version = if state == "ready" { "1.2.0".into() } else { Value::Null };
            assert_eq!(app.state, state, "{home} {name}");
            assert_eq!((app.version, app.live), (Some(version.into()), Some(Lossless::Null)));
        }
    }
    let (main, work) = (only(&report(json!({})), &claude(), &[]), only(&report(json!({})), &work(), &[]));
    let args = vec!["--claude".to_owned()];
    assert_eq!(main.install, Install { args: args.clone(), claude_config_dir: None });
    assert_eq!(main.command.as_deref(), Some("asb bridge install --claude"));
    assert_eq!(work.install, Install { args, claude_config_dir: Some(EXTRA.into()) });
    assert_eq!(work.command.as_deref(), Some("CLAUDE_CONFIG_DIR=~/.claude-work asb bridge install --claude"));
    // No projectsDir: the default Claude home.
    let source = json!({ "id": "c", "provider": "claude-desktop-code", "enabled": true, "label": "C" });
    assert_eq!(only(&report(json!({ "claudeHomes": [] })), &source, &[]).state, "unknown");
    // The default folder has the separators of this system.
    let app = apps_of(&report(json!({})), &json!([source]), &[], Platform::CURRENT, HOME).remove(0);
    assert_eq!(app.state, "ready");
}

#[test]
fn opencode_rules_1_to_5_match_in_order() {
    let old = json!({ "warning": "OpenCode is older than 2.1.2; the ASB Bridge plugin will not load.", "versionMatches": false });
    for (name, change, state) in [
        ("1 foreign", json!({ "plugin": "foreign", "warning": "old", "versionMatches": false }), "conflict"),
        ("1 modified", json!({ "plugin": "modified" }), "conflict"),
        ("2 missing", json!({ "plugin": "missing", "warning": "old" }), "missing"),
        ("3 old app", old, "old-app"),
        ("4 old version", json!({ "versionMatches": false }), "update"),
        ("4 old skill", json!({ "skillCurrent": false }), "update"),
        ("5 ready", json!({}), "ready"),
    ] {
        let status = report(json!({ "opencode": opencode(change) }));
        assert_eq!(only(&status, &opencode_source(), &[]).state, state, "{name}");
    }
    let app = only(&report(json!({})), &opencode_source(), &[]);
    assert_eq!((app.version, app.live), (Some("1.2.0".into_lossless()), Some(Lossless::Number(2.0))));
    assert_eq!(app.install, Install { args: vec!["--opencode".into()], claude_config_dir: None });
    assert_eq!(app.command.as_deref(), Some("asb bridge install --opencode"));
    let mut status = opencode(json!({}));
    status.as_object_mut().unwrap().retain(|name, _| name != "version" && name != "liveReceiverSessions");
    let app = only(&report(json!({ "opencode": status })), &opencode_source(), &[]);
    assert_eq!((app.version, app.live), (Some(Lossless::Null), Some(Lossless::Number(0.0))));
}

trait IntoLossless {
    fn into_lossless(self) -> Lossless;
}

impl IntoLossless for &str {
    fn into_lossless(self) -> Lossless {
        Lossless::String(self.into())
    }
}

#[test]
fn disabled_sources_and_other_providers_are_left_out_labels_fall_back_to_name_and_id() {
    let list = json!([
        with(&codex(), json!({ "enabled": false })),
        { "id": "x", "provider": "claude-cli", "enabled": true, "label": "CLI" },
        with(&claude(), json!({ "enabled": "yes" })),
        with(&opencode_source(), json!({ "label": "", "name": "Named" })),
        with(&work(), json!({ "label": "", "name": "" })),
    ]);
    let apps = apps_of(&report(json!({})), &list, &[], LINUX, HOME);
    let names: Vec<_> = apps.iter().map(|app| (app.source_id.to_string_lossy(), app.label.to_string_lossy())).collect();
    assert_eq!(names, [("opencode".into(), "Named".into()), ("claude-work".into(), "claude-work".into())]);
}

#[test]
fn live_counts_codex_only_its_own_receiver_threads_claude_null_opencode_all_its_ids() {
    let threads = [
        json!({ "id": "a", "provider": "codex", "sourceId": "codex" }),
        json!({ "id": "row-b", "externalId": "b", "provider": "codex", "sourceId": "codex" }),
        json!({ "id": "c", "provider": "codex", "sourceId": "codex-personal" }),
        json!({ "id": "d", "provider": "codex" }),
        json!({ "id": "e", "provider": "claude-desktop-code", "sourceId": "codex" }),
        json!({ "id": "row-b2", "externalId": "row-b", "provider": "codex", "sourceId": "codex" }),
    ];
    let status = report(json!({ "liveReceiverSessions": ["a", "b", "c", "d", "e", "row-b", "zzz"] }));
    let live = |source: &Value| only(&status, source, &threads).live.unwrap();
    // a, b, row-b match; d belongs to source id "codex" through its provider fallback.
    assert_eq!(live(&codex()), Lossless::Number(4.0));
    assert_eq!(live(&with(&codex(), json!({ "id": "codex-personal" }))), Lossless::Number(1.0));
    assert_eq!([live(&claude()), live(&work())], [Lossless::Null, Lossless::Null]);
    assert_eq!(live(&opencode_source()), Lossless::Number(2.0));
}

#[test]
fn install_command_writes_home_relative_posix_and_powershell_forms_else_null() {
    let command = |provider: &str, install: Install, platform: Platform| {
        let home = if platform.is_windows() { r"C:\Users\u" } else { "/home/u" };
        install_command(provider, &install, platform, home).unwrap()
    };
    let codex = |home: &str, platform| {
        let args = vec!["--codex-home".into(), home.into()];
        command("codex", Install { args, claude_config_dir: None }, platform)
    };
    let claude = |home: Option<&str>, platform| {
        let install = Install { args: vec!["--claude".into()], claude_config_dir: home.map(str::to_owned) };
        command("claude-desktop-code", install, platform)
    };
    for (home, wanted) in [
        ("/home/u/.codex", Some("~/.codex")),
        ("/home/u/.codex-personal", Some("~/.codex-personal")),
        ("/home/u", Some("~")),
        ("/srv/.codex", None),
        ("/home/u/my codex", None),
        ("/home/u/$(x)", None),
    ] {
        assert_eq!(codex(home, LINUX), wanted.map(|home| format!("asb bridge install --codex-home {home}")), "{home}");
    }
    let extra = "CLAUDE_CONFIG_DIR=~/.claude-work asb bridge install --claude";
    assert_eq!(claude(None, LINUX).as_deref(), Some("asb bridge install --claude"));
    assert_eq!(claude(Some("/home/u/.claude-work"), LINUX).as_deref(), Some(extra));
    assert_eq!(claude(Some("/tmp/claude"), LINUX), None);
    let windows = Platform::Windows;
    for (home, wanted) in [
        (r"C:\Users\u\.codex", Some(r#""$env:USERPROFILE\.codex""#)),
        (r"C:\Users\u\My Codex", Some(r#""$env:USERPROFILE\My Codex""#)),
        (r"C:\Users\u", Some(r#""$env:USERPROFILE""#)),
        (r"D:\codex", None),
        (r"C:\Users\u\a$b", None),
    ] {
        let wanted = wanted.map(|home| format!("asb bridge install --codex-home {home}"));
        assert_eq!(codex(home, windows), wanted, "{home}");
    }
    let extra = r#"$env:CLAUDE_CONFIG_DIR = "$env:USERPROFILE\.claude-work"; asb bridge install --claude"#;
    assert_eq!(claude(Some(r"C:\Users\u\.claude-work"), windows).as_deref(), Some(extra));
    assert_eq!(claude(None, windows).as_deref(), Some("asb bridge install --claude"));
    let install = Install { args: vec!["--opencode".into()], claude_config_dir: None };
    assert_eq!(command("opencode", install, LINUX).as_deref(), Some("asb bridge install --opencode"));
}

type RunCli = Box<dyn Fn(&CliCall) -> LocalFuture<io::Result<CliRun>>>;

/// A coverage with a made-up command, clock, and group.
struct Service {
    coverage: Coverage,
    calls: Rc<RefCell<Vec<CliCall>>>,
    clock: Arc<AtomicI64>,
}

impl Service {
    fn new(change: impl FnOnce(&mut CoverageOptions), sources_list: &Value, run_cli: RunCli) -> Self {
        let (calls, clock) = (Rc::<RefCell<Vec<CliCall>>>::default(), Arc::new(AtomicI64::new(1_000)));
        let (kept, now) = (calls.clone(), clock.clone());
        let list: Rc<Vec<AppSource>> = sources(sources_list);
        let mut options = CoverageOptions::new(
            Box::new(move |call| {
                kept.borrow_mut().push(call.clone());
                run_cli(&call)
            }),
            Box::new(move || ready((*list).clone())),
            Box::new(|| ready(Ok(Rc::new(RefCell::new(Board::default()))))),
            Box::new(|| OwnMachine { machine_id: "m1".into(), name: "Desk".into(), asb_version: "1.12.0".into() }),
            LINUX,
            HOME,
        );
        options.now = Arc::new(move || now.load(Ordering::SeqCst));
        change(&mut options);
        Self { coverage: Coverage::new(options), calls, clock }
    }

    /// The command always gives this status.
    fn of(status: Value) -> Self {
        Self::new(|_| {}, &all_sources(), always(status))
    }

    fn with_group(group: &Rc<FakeGroup>) -> Self {
        let group = group.clone();
        Self::new(|options| options.group = Some(group), &all_sources(), always(report(json!({}))))
    }

    fn advance(&self, ms: i64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    fn count(&self) -> usize {
        self.calls.borrow().len()
    }

    /// The first words of the calls.
    fn kinds(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|call| call.args[0].clone()).collect()
    }

    async fn status(&self, is_forced: bool) -> Value {
        self.coverage.status(is_forced).await.to_value()
    }

    async fn install(&self, body: Value) -> (u16, Value) {
        both(self.coverage.install(&body.into()).await.unwrap())
    }

    async fn report(&self) -> (u16, Value) {
        both(self.coverage.report().await)
    }

    /// The entry of a machine in the status.
    async fn machine(&self, id: &str, is_forced: bool) -> Value {
        let status = self.status(is_forced).await;
        let machines = status["machines"].as_array().unwrap();
        machines.iter().find(|machine| machine["machineId"] == id).unwrap().clone()
    }
}

fn both(reply: PeerReply) -> (u16, Value) {
    (reply.status, reply.body.to_value())
}

fn error(status: u16, text: &str) -> (u16, Value) {
    (status, json!({ "error": text }))
}

fn done(stdout: impl ToString) -> CliRun {
    CliRun { code: Some(0), stdout: stdout.to_string(), stderr: String::new() }
}

fn always(status: Value) -> RunCli {
    Box::new(move |_| ready(Ok(done(&status))))
}

/// A run that ends when the test sends its end.
type Gate = Rc<RefCell<Option<oneshot::Sender<()>>>>;

/// Waits for the gate, and gives the end of the run then.
fn gated(gate: &Gate, end: impl FnOnce() -> CliRun + 'static) -> LocalFuture<io::Result<CliRun>> {
    let (sender, receiver) = oneshot::channel();
    *gate.borrow_mut() = Some(sender);
    Box::pin(async move {
        receiver.await.unwrap();
        Ok(end())
    })
}

fn open(gate: &Gate) {
    gate.take().expect("the run waits").send(()).unwrap();
}

fn status_args(homes: &[&str]) -> Vec<String> {
    let homes = homes.iter().flat_map(|home| ["--claude-home", home]);
    ["status", "--json"].into_iter().chain(homes).map(str::to_owned).collect()
}

fn states(check: &Check) -> Vec<&'static str> {
    check.apps().iter().map(|app| app.state).collect()
}

#[test]
fn the_check_runs_the_cli_once_per_ttl_again_with_force_and_once_for_parallel_calls() {
    run(async {
        let service = Service::of(report(json!({})));
        let first = service.coverage.local(false).await;
        let wanted = CliCall { args: status_args(&[CLAUDE, EXTRA]), timeout: Duration::from_secs(30), env: Vec::new() };
        assert_eq!(service.calls.borrow()[0], wanted);
        let found = first.found.as_ref().unwrap();
        assert_eq!((&found.expected_version, found.has_bun), (&Some("1.2.0".into_lossless()), true));
        assert_eq!((first.checked_at_ms, states(&first)), (1_000, vec!["ready"; 4]));
        service.advance(59_999);
        assert!(Rc::ptr_eq(&service.coverage.local(false).await, &first));
        assert_eq!(service.count(), 1);
        service.coverage.local(true).await;
        assert_eq!(service.count(), 2);
        service.advance(60_000);
        let (a, b) = tokio::join!(service.coverage.local(false), service.coverage.local(true));
        assert!(Rc::ptr_eq(&a, &b));
        assert_eq!(service.count(), 3);
        let apps: Vec<_> = a.apps().iter().map(|app| app.to_json().to_value()).collect();
        let wanted = json!({ "api": 1, "expectedVersion": "1.2.0", "machines": [{ "machineId": "m1", "name": "Desk", "isSelf": true,
            "online": true, "lastOkAtMs": 120_999, "asbVersion": "1.12.0", "expectedVersion": "1.2.0", "state": "ok", "checking": false,
            "checkedAtMs": 120_999, "apps": apps, "live": null }] });
        assert_eq!(text_of(&service.coverage.status(false).await), wanted.to_string());
        assert_eq!(service.count(), 3);
        service.status(true).await;
        assert_eq!(service.count(), 4);
    });
}

#[test]
fn the_same_claude_home_goes_once_to_the_cli_and_disabled_claude_sources_are_left_out() {
    run(async {
        let list =
            json!([claude(), with(&claude(), json!({ "id": "other" })), with(&work(), json!({ "enabled": false }))]);
        let service = Service::new(|_| {}, &list, always(report(json!({}))));
        service.coverage.local(false).await;
        assert_eq!(service.calls.borrow()[0].args, status_args(&[CLAUDE]));
    });
}

/// A service whose command waits for the gate, with short waits.
fn slow_service(gate: &Gate) -> Service {
    let gate = gate.clone();
    let run_cli: RunCli = Box::new(move |_| gated(&gate, || done(report(json!({})))));
    let short = |options: &mut CoverageOptions| {
        options.wait = Duration::from_millis(20);
        options.report_wait = Duration::from_millis(30);
    };
    Service::new(short, &all_sources(), run_cli)
}

#[test]
fn a_slow_cli_gives_checking_after_wait_ms_and_ok_later() {
    run(async {
        let gate = Gate::default();
        let service = slow_service(&gate);
        let early = service.status(false).await;
        let own = &early["machines"][0];
        assert_eq!([&own["state"], &own["checking"]], [&json!("checking"), &json!(true)]);
        assert_eq!(
            [&own["apps"], &own["checkedAtMs"], &early["expectedVersion"]],
            [&json!([]), &Value::Null, &json!("")]
        );
        open(&gate);
        let later = service.status(false).await;
        let own = &later["machines"][0];
        assert_eq!([&own["state"], &own["checking"]], [&json!("ok"), &json!(false)]);
        assert_eq!((own["apps"].as_array().unwrap().len(), service.count()), (4, 1));
    });
}

#[test]
fn a_failed_check_gives_the_fixed_error_text_and_no_cli_output() {
    run(async {
        let run_of = |code: Option<i32>, stdout: &str| {
            let end = CliRun { code, stdout: stdout.into(), stderr: "/secret".into() };
            Box::new(move |_: &CliCall| ready(Ok(end.clone()))) as RunCli
        };
        let runs = [
            run_of(Some(1), "/secret/path stack"),
            run_of(Some(0), "{bad json /secret/path"),
            run_of(None, ""),
            Box::new(|_| ready(Err(io::Error::other("/secret/path")))),
            // No baseline case: forms of the JSON that the check cannot read.
            run_of(Some(0), "null"),
            run_of(Some(0), "[]"),
            run_of(Some(0), "{\"opencode\":{}}"),
            run_of(Some(0), "{\"opencode\":{},\"codex\":{}}"),
        ];
        for run_cli in runs {
            let service = Service::new(|_| {}, &all_sources(), run_cli);
            let reply = service.status(false).await;
            let own = &reply["machines"][0];
            assert_eq!(own["state"], "error");
            assert_eq!(own["error"], "ASB cannot check ASB Bridge. Run asb bridge status in a terminal.");
            assert_eq!(own["apps"], json!([]));
            assert!(!reply.to_string().contains("secret"));
        }
    });
}

/// No baseline test: a board that cannot load is a failed check, and a panic of a reader too (each error of 1.26.0 is one).
#[test]
fn a_check_with_no_board_is_a_failed_check_and_the_next_one_starts_again() {
    run(async {
        let is_broken = Rc::new(Cell::new(true));
        let broken = is_broken.clone();
        let change = |options: &mut CoverageOptions| {
            options.read_board = Box::new(move || {
                assert!(!broken.get(), "a made-up panic");
                ready(Ok(Rc::new(RefCell::new(Board::default()))))
            });
        };
        let service = Service::new(change, &all_sources(), always(report(json!({}))));
        assert_eq!(service.coverage.local(false).await.found, None);
        is_broken.set(false);
        assert_eq!(states(&*service.coverage.local(true).await), ["ready"; 4]);
    });
}

const NOTHING: &str = "This profile has nothing to install.";

#[test]
fn install_checks_the_body_and_gives_404_when_nothing_can_install() {
    run(async {
        let service = Service::of(report(json!({})));
        for body in [
            json!(null),
            json!([]),
            json!("codex"),
            json!({}),
            json!({ "sourceId": "" }),
            json!({ "sourceId": "x".repeat(81) }),
            json!({ "sourceId": 5 }),
            json!({ "all": false }),
            json!({ "all": "true" }),
            json!({ "sourceId": "codex", "all": true }),
            json!({ "sourceId": "codex", "extra": 1 }),
        ] {
            assert_eq!(service.install(body.clone()).await, error(400, "Invalid install request."), "{body}");
        }
        assert_eq!(service.count(), 0);
        for body in [json!({ "sourceId": "codex" }), json!({ "sourceId": "x".repeat(80) }), json!({ "all": true })] {
            assert_eq!(service.install(body).await, error(404, NOTHING));
        }
        assert_eq!(service.count(), 1);
    });
}

fn old_codex() -> Value {
    report(json!({ "codex": [codex_item(json!({ "skillCurrent": false }))] }))
}

#[test]
fn install_runs_one_codex_profile_then_a_forced_check() {
    run(async {
        let old = json!([codex_item(json!({ "plugin": plugin(json!({ "versionMatches": false })) }))]);
        let service = Service::of(report(json!({ "codex": old })));
        let (status, body) = service.install(json!({ "sourceId": "codex" })).await;
        let calls = service.calls.take();
        let check = status_args(&[CLAUDE, EXTRA]);
        let install = ["install", "--codex-home", CODEX].map(str::to_owned).to_vec();
        assert_eq!(calls.iter().map(|call| &call.args).collect::<Vec<_>>(), [&check, &install, &check]);
        assert_eq!((calls[1].timeout, calls[1].env.len()), (Duration::from_secs(180), 0));
        assert_eq!((status, &body["ok"]), (200, &json!(true)));
    });
}

#[test]
fn install_all_runs_the_plain_targets_together_and_an_extra_claude_home_with_its_env() {
    run(async {
        let missing = |home| claude_item(home, json!({ "skill": "missing", "skillCurrent": null }));
        let status = report(json!({ "codex": [], "claudeHomes": [missing(CLAUDE), missing(EXTRA)],
            "opencode": opencode(json!({ "plugin": "missing" })) }));
        let installs = Cell::new(0);
        let run_cli: RunCli = Box::new(move |call| {
            if call.args[0] == "status" {
                return ready(Ok(done(&status)));
            }
            installs.set(installs.get() + 1);
            let number = installs.get();
            let stderr = if number == 2 { format!("err {number}") } else { String::new() };
            let code = Some(i32::from(number == 2));
            ready(Ok(CliRun { code, stdout: format!("out {number}"), stderr }))
        });
        let service = Service::new(|_| {}, &all_sources(), run_cli);
        let result = service.install(json!({ "all": true })).await;
        let calls = service.calls.take();
        let installs: Vec<_> = calls.iter().filter(|call| call.args[0] == "install").cloned().collect();
        let call = |args: &[&str], env: &[(&str, &str)]| CliCall {
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            timeout: Duration::from_secs(180),
            env: env.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect(),
        };
        let plain = call(&["install", "--codex-home", CODEX, "--claude", "--opencode"], &[]);
        assert_eq!(installs, [plain, call(&["install", "--claude"], &[("CLAUDE_CONFIG_DIR", EXTRA)])]);
        assert_eq!(calls.last().unwrap().args[0], "status");
        assert_eq!(result, (200, json!({ "ok": false, "output": "out 1\nout 2\nerr 2" })));
    });
}

#[test]
fn a_second_install_while_one_runs_gets_409_and_output_keeps_the_last_4000_characters() {
    run(async {
        let gate = Gate::default();
        let gates = gate.clone();
        // Half an emoji at the cut stays, as in the JSON of Node.js.
        let output = format!("{}😀{}END \n", "a".repeat(5000), "b".repeat(3996));
        let run_cli: RunCli = Box::new(move |call| {
            if call.args[0] == "status" {
                return ready(Ok(done(old_codex())));
            }
            let output = output.clone();
            gated(&gates, move || done(output))
        });
        let service = Service::new(|_| {}, &all_sources(), run_cli);
        let body: Lossless = json!({ "sourceId": "codex" }).into();
        let first = service.coverage.install(&body);
        let busy = error(409, "An install is running. Wait for it to end.");
        assert_eq!(service.install(json!({ "sourceId": "codex" })).await, busy);
        // The body check comes first.
        assert_eq!(service.install(json!({})).await.0, 400);
        until("the install", || gate.borrow().is_some()).await;
        open(&gate);
        let Some(Lossless::String(output)) = first.await.unwrap().body.get("output").cloned() else { panic!() };
        assert_eq!((output.len(), output.as_slice()[0]), (4000, 0xde00));
        assert!(output.as_slice().ends_with(Units::from("END").as_slice()));
        let again = spawn_local(service.coverage.install(&body));
        until("the next install", || gate.borrow().is_some()).await;
        open(&gate);
        assert_eq!(again.await.unwrap().unwrap().status, 200);
    });
}

/// No baseline test: a caller that goes away does not stop the install, and a command that cannot start ends it with its error.
#[test]
fn an_install_ends_also_without_its_caller_and_after_an_error() {
    run(async {
        let gate = Gate::default();
        let (gates, fails) = (gate.clone(), Cell::new(true));
        let run_cli: RunCli = Box::new(move |call| match &*call.args[0] {
            "status" => ready(Ok(done(old_codex()))),
            _ if fails.take() => ready(Err(io::Error::other("no command"))),
            _ => gated(&gates, || done("ok")),
        });
        let service = Service::new(|_| {}, &all_sources(), run_cli);
        let body: Lossless = json!({ "sourceId": "codex" }).into();
        let failed = service.coverage.install(&body).await;
        assert_eq!(failed.err().unwrap().to_string(), "no command");
        drop(service.coverage.install(&body));
        until("the install", || gate.borrow().is_some()).await;
        assert_eq!(service.install(json!({ "all": true })).await.0, 409);
        open(&gate);
        until("the last check", || service.kinds() == ["status", "install", "install", "status"]).await;
        assert_eq!(service.install(json!({ "sourceId": "none" })).await.0, 404);
    });
}

fn check_after_an_install(is_status_first: bool) {
    run(async {
        let (install_gate, status_gate) = (Gate::default(), Gate::default());
        let (installs, checks) = (install_gate.clone(), status_gate.clone());
        let (is_installed, runs) = (Rc::new(Cell::new(false)), Cell::new(0));
        let run_cli: RunCli = Box::new(move |call| {
            if call.args[0] == "install" {
                let is_installed = is_installed.clone();
                return gated(&installs, move || {
                    is_installed.set(true);
                    done("ok")
                });
            }
            // The state is read when the run starts.
            let state = if is_installed.get() { report(json!({})) } else { old_codex() };
            runs.set(runs.get() + 1);
            if runs.get() == 2 { gated(&checks, move || done(state)) } else { ready(Ok(done(state))) }
        });
        let service = Service::new(|_| {}, &all_sources(), run_cli);
        let install = service.coverage.install(&json!({ "sourceId": "codex" }).into());
        until("the install", || install_gate.borrow().is_some()).await;
        let coverage = service.coverage.clone();
        let during = spawn_local(async move { coverage.status(true).await });
        until("the check", || status_gate.borrow().is_some()).await;
        if is_status_first {
            open(&status_gate);
            during.await.unwrap();
            open(&install_gate);
        } else {
            open(&install_gate);
            settle().await;
            open(&status_gate);
            during.await.unwrap();
        }
        assert_eq!(install.await.unwrap().status, 200);
        let kinds = service.kinds();
        assert_eq!(kinds.last().unwrap(), "status");
        assert_eq!(states(&*service.coverage.local(false).await)[0], "ready");
        assert_eq!(service.status(false).await["machines"][0]["apps"][0]["state"], "ready");
    });
}

#[test]
fn the_check_after_an_install_starts_after_the_last_install_run_status_first() {
    check_after_an_install(true);
}

#[test]
fn the_check_after_an_install_starts_after_the_last_install_run_install_first() {
    check_after_an_install(false);
}

#[test]
fn coverage_apps_uses_the_win32_path_rules_for_a_win32_platform() {
    let home = r"C:\Users\me";
    let status = report(json!({ "codex": [codex_item(json!({ "home": r"c:\users\me\.codex" }))] }));
    let source = json!({ "id": "codex", "provider": "codex", "enabled": true, "label": "Codex", "dataDir": r"C:\Users\me\.codex" });
    let app = apps_of(&status, &json!([source]), &[], Platform::Windows, home).remove(0);
    assert_eq!(app.state, "ready");
    assert_eq!(app.install.args, ["--codex-home", r"C:\Users\me\.codex"]);
    assert_eq!(app.command.as_deref(), Some(r#"asb bridge install --codex-home "$env:USERPROFILE\.codex""#));
    let missing = claude_item(r"c:\users\me\.claude-work", json!({ "skill": "missing", "skillCurrent": null }));
    let status = report(json!({ "claude": { "home": r"C:\Users\me\.claude" }, "claudeHomes": [missing] }));
    let work = json!({ "id": "work", "provider": "claude-desktop-code", "enabled": true, "label": "Work", "projectsDir": r"C:\Users\me\.claude-work\projects" });
    let app = apps_of(&status, &json!([work]), &[], Platform::Windows, home).remove(0);
    assert_eq!(app.state, "missing");
    assert_eq!(app.install.claude_config_dir.as_deref(), Some(r"C:\Users\me\.claude-work"));
    let command = r#"$env:CLAUDE_CONFIG_DIR = "$env:USERPROFILE\.claude-work"; asb bridge install --claude"#;
    assert_eq!(app.command.as_deref(), Some(command));
}

#[test]
fn an_off_codex_profile_is_not_installable() {
    run(async {
        let off = json!([codex_item(json!({ "plugin": plugin(json!({ "enabled": false })) }))]);
        let service = Service::of(report(json!({ "codex": off })));
        let check = service.coverage.local(false).await;
        assert_eq!((check.apps()[0].state, check.apps()[0].can_install), ("off", false));
        assert_eq!(service.install(json!({ "sourceId": "codex" })).await, error(404, NOTHING));
    });
}

#[test]
fn report_gives_the_member_body_without_install_data_or_paths() {
    run(async {
        let folder = "/srv/private-data/.codex";
        let outside = with(&codex(), json!({ "id": "codex-other", "label": "Server", "dataDir": folder }));
        let list = json!([codex(), claude(), work(), opencode_source(), outside]);
        let status = report(json!({ "codex": [codex_item(json!({})), codex_item(json!({ "home": folder }))] }));
        let service = Service::new(|_| {}, &list, always(status));
        let reply = service.coverage.report().await;
        let check = service.coverage.local(false).await;
        let app = |app: &CoverageApp| {
            let mut app = app.to_json().to_value();
            app.as_object_mut().unwrap().retain(|name, _| name != "install" && name != "canInstall");
            app
        };
        let apps: Vec<_> = check.apps().iter().map(app).collect();
        let wanted =
            json!({ "api": 1, "asbVersion": "1.12.0", "checkedAtMs": 1_000, "expectedVersion": "1.2.0", "apps": apps });
        let text = text_of(&reply.body);
        assert_eq!((reply.status, &text), (200, &wanted.to_string()));
        assert_eq!(apps.last().unwrap()["command"], Value::Null);
        for part in ["srv", "private-data", HOME, "synthetic"] {
            assert!(!text.contains(part), "{part}");
        }
        assert_eq!(service.count(), 1);
    });
}

#[test]
fn agy_coverage_is_local_without_changing_the_provider_list_of_the_v1_member_report() {
    run(async {
        let agy = json!({ "id": "antigravity", "provider": "antigravity", "enabled": true });
        let status =
            report(json!({ "agy": { "detected": true, "listOk": true, "files": "ok", "bun": true, "hook": "installed",
            "registered": true, "enabled": true, "versionMatches": true, "liveReceivers": 1 } }));
        let service = Service::new(|_| {}, &json!([codex(), agy]), always(status));
        let check = service.coverage.local(false).await;
        let list: Vec<_> = check.apps().iter().map(|app| (&*app.provider, app.state)).collect();
        assert_eq!(list, [("codex", "ready"), ("antigravity", "ready")]);
        let (_, body) = service.report().await;
        let providers: Vec<_> = body["apps"].as_array().unwrap().iter().map(|app| &app["provider"]).collect();
        assert_eq!(providers, ["codex"]);
    });
}

const CHECKING: &str = "ASB is checking ASB Bridge.";

#[test]
fn report_is_503_while_the_first_check_runs_and_the_error_body_after_a_failed_check() {
    run(async {
        assert_eq!(slow_service(&Gate::default()).report().await, error(503, CHECKING));
        let run_cli: RunCli = Box::new(|_| ready(Ok(CliRun { code: Some(1), ..CliRun::default() })));
        let failed = Service::new(|_| {}, &all_sources(), run_cli);
        let wanted = json!({ "api": 1, "asbVersion": "1.12.0", "checkedAtMs": 1_000, "expectedVersion": "", "apps": [], "error": "check" });
        let reply = failed.coverage.report().await;
        assert_eq!((reply.status, text_of(&reply.body)), (200, wanted.to_string()));
    });
}

type Answer = Box<dyn Fn(&str, usize) -> LocalFuture<Option<(u16, Lossless)>>>;

/// A group whose members answer with a function of their ID and the number of the call.
struct FakeGroup {
    members: RefCell<Vec<Value>>,
    calls: RefCell<Vec<String>>,
    answer: Answer,
}

impl CoverageGroup for FakeGroup {
    fn members(&self) -> LocalFuture<Option<Vec<Lossless>>> {
        let own = json!({ "machineId": "m1", "name": "Desk", "online": true, "lastOkAtMs": 1, "isSelf": true, "asbVersion": "1.12.0" });
        let members = self.members.borrow();
        ready(Some([&own].into_iter().chain(&*members).map(|member| member.clone().into()).collect()))
    }

    fn bridge_of(&self, machine_id: &str) -> LocalFuture<Option<(u16, Lossless)>> {
        self.calls.borrow_mut().push(machine_id.to_owned());
        (self.answer)(machine_id, self.calls.borrow().len())
    }
}

fn group(members: &[Value], answer: Answer) -> Rc<FakeGroup> {
    Rc::new(FakeGroup { members: RefCell::new(members.to_vec()), calls: RefCell::default(), answer })
}

fn member(id: &str, name: &str) -> Value {
    json!({ "machineId": id, "name": name, "online": true, "lastOkAtMs": 500, "addresses": [], "isSelf": false, "asbVersion": "1.11.0" })
}

fn answers(status: u16, body: Value) -> Answer {
    Box::new(move |_, _| ready(Some((status, body.clone().into()))))
}

fn member_app(change: Value) -> Value {
    let app = json!({ "sourceId": "codex", "label": "Codex", "provider": "codex", "state": "ready", "version": "1.2.0", "live": 1,
        "command": "asb bridge install --codex-home ~/.codex" });
    with(&app, change)
}

fn member_body(change: Value) -> Value {
    let body = json!({ "api": 1, "asbVersion": "1.12.0", "checkedAtMs": 900, "expectedVersion": "1.2.0", "apps": [member_app(json!({}))] });
    with(&body, change)
}

#[test]
fn status_adds_offline_and_ok_members_after_this_machine_in_group_order() {
    run(async {
        let mut body: Lossless = member_body(json!({})).into();
        // A label that another program cut inside an emoji.
        let half = read_json(r#""Codex \ud800""#);
        let Lossless::Object(fields) = &mut body else { panic!() };
        let Some(Lossless::Array(apps)) = fields.get_mut(&Units::from("apps")) else { panic!() };
        let Lossless::Object(app) = &mut apps[0] else { panic!() };
        app.insert("label".into(), half);
        let answer: Answer = Box::new(move |_, _| ready(Some((200, body.clone()))));
        let members = [with(&member("off", "Off"), json!({ "online": false })), member("lap", "Lap")];
        let group = group(&members, answer);
        let service = Service::with_group(&group);
        let reply = service.coverage.status(false).await;
        let machines = reply.to_value()["machines"].as_array().unwrap().clone();
        let list: Vec<_> =
            machines.iter().map(|item| json!([item["machineId"], item["isSelf"], item["state"]])).collect();
        assert_eq!(list, [json!(["m1", true, "ok"]), json!(["off", false, "offline"]), json!(["lap", false, "ok"])]);
        let off = json!({ "machineId": "off", "name": "Off", "isSelf": false, "online": false, "lastOkAtMs": 500, "asbVersion": "1.11.0",
            "expectedVersion": "", "state": "offline", "checking": false, "checkedAtMs": null, "apps": [], "live": null });
        let app = member_app(json!({ "label": "Codex \u{fffd}", "canInstall": false }));
        let lap = json!({ "machineId": "lap", "name": "Lap", "isSelf": false, "online": true, "lastOkAtMs": 500, "asbVersion": "1.11.0",
            "expectedVersion": "1.2.0", "state": "ok", "checking": false, "checkedAtMs": 900, "apps": [app], "live": null });
        assert_eq!([machines[1].to_string(), machines[2].to_string()], [off.to_string(), lap.to_string()]);
        let keys = |machine: &Value| machine.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&machines[2]), keys(&machines[0]));
        assert_eq!(*group.calls.borrow(), ["lap"]);
    });
}

#[test]
fn a_member_body_that_asb_cannot_read_is_an_error_with_the_exact_text() {
    run(async {
        let app = |change| member_body(json!({ "apps": [member_app(change)] }));
        for body in [
            json!(null),
            json!([]),
            member_body(json!({ "api": 2 })),
            app(json!({ "extra": 1 })),
            app(json!({ "state": "great" })),
            app(json!({ "live": 10_001 })),
            app(json!({ "live": 1.5 })),
            app(json!({ "command": "asb bridge install\n--claude" })),
            app(json!({ "command": "x".repeat(301) })),
            app(json!({ "sourceId": "" })),
            app(json!({ "sourceId": "x".repeat(81) })),
            app(json!({ "label": "x".repeat(81) })),
            app(json!({ "provider": "claude-cli" })),
            app(json!({ "version": 1 })),
            member_body(json!({ "apps": vec![member_app(json!({})); 33] })),
            member_body(json!({ "error": "other" })),
            member_body(json!({ "asbVersion": "x".repeat(41) })),
            member_body(json!({ "expectedVersion": null })),
        ] {
            let service = Service::with_group(&group(&[member("lap", "Lap")], answers(200, body.clone())));
            let lap = service.machine("lap", false).await;
            let wanted = json!(["error", "Lap sent a bridge state that ASB cannot read.", [], null]);
            assert_eq!(json!([lap["state"], lap["error"], lap["apps"], lap["live"]]), wanted, "{body}");
        }
        let mut infinite: Lossless = member_body(json!({})).into();
        let Lossless::Object(fields) = &mut infinite else { panic!() };
        fields.insert("checkedAtMs".into(), Lossless::Number(f64::INFINITY));
        assert!(!valid_report(&infinite));
    });
}

#[test]
fn member_replies_map_to_error_old_checking_and_error_texts() {
    run(async {
        let lap = [member("lap", "Lap")];
        let failed = member_body(json!({ "apps": [], "expectedVersion": "", "error": "check" }));
        let value = Service::with_group(&group(&lap, answers(200, failed))).machine("lap", false).await;
        let wanted = json!(["error", "ASB on Lap cannot check ASB Bridge.", 900, []]);
        assert_eq!(json!([value["state"], value["error"], value["checkedAtMs"], value["apps"]]), wanted);

        let old = group(&lap, answers(404, json!({ "error": "Route is not available." })));
        let peers = json!({ "peers": [{ "machineId": "lap" }, { "machineId": "lap" }, { "machineId": "other" }] });
        let change = |options: &mut CoverageOptions| {
            options.group = Some(old);
            options.remote_peers = Some(Box::new(move || peers.clone().into()));
        };
        let service = Service::new(change, &all_sources(), always(report(json!({}))));
        let wanted = json!({ "machineId": "lap", "name": "Lap", "isSelf": false, "online": true, "lastOkAtMs": 500, "asbVersion": "1.11.0",
            "expectedVersion": "", "state": "old", "checking": false, "checkedAtMs": null, "apps": [], "live": 2 });
        assert_eq!(service.machine("lap", false).await, wanted);
        let no_relay = Service::with_group(&group(&lap, answers(404, json!({}))));
        assert_eq!(no_relay.machine("lap", false).await["live"], Value::Null);

        let answer: Answer = Box::new(|_, call| {
            let (status, body) = if call == 1 { error(503, CHECKING) } else { (200, member_body(json!({}))) };
            ready(Some((status, body.into())))
        });
        let checking = group(&lap, answer);
        let busy = Service::with_group(&checking);
        let first = busy.machine("lap", false).await;
        assert_eq!(json!([first["state"], first["apps"], first["live"]]), json!(["checking", [], null]));
        // A 503 is not cached: the next call asks again.
        assert_eq!(busy.machine("lap", false).await["state"], "ok");
        assert_eq!(checking.calls.borrow().len(), 2);

        let panics: Answer = Box::new(|_, _| Box::pin(async { panic!("a made-up panic") }));
        for answer in [answers(500, json!({})), Box::new(|_, _| ready(None)), panics] {
            let value = Service::with_group(&group(&lap, answer)).machine("lap", false).await;
            let wanted = json!(["error", "ASB cannot get the bridge state of Lap.", null]);
            assert_eq!(json!([value["state"], value["error"], value["live"]]), wanted);
        }
    });
}

#[test]
fn member_values_are_cached_for_member_ttl_ms_force_asks_again_and_a_machine_that_left_loses_its_cache() {
    run(async {
        let group = group(&[member("lap", "Lap")], answers(200, member_body(json!({}))));
        let count = || group.calls.borrow().len();
        let service = Service::with_group(&group);
        service.status(false).await;
        service.advance(59_999);
        assert_eq!(service.machine("lap", false).await["state"], "ok");
        assert_eq!(count(), 1);
        service.advance(1);
        service.status(false).await;
        assert_eq!(count(), 2);
        service.status(true).await;
        assert_eq!(count(), 3);
        group.members.borrow_mut().clear();
        assert_eq!(service.status(false).await["machines"].as_array().unwrap().len(), 1);
        group.members.borrow_mut().push(member("lap", "Lap"));
        service.status(false).await;
        assert_eq!(count(), 4);
    });
}

#[test]
fn one_request_per_member_at_a_time_and_a_slow_member_is_checking_after_the_shared_deadline() {
    run(async {
        let gates: Rc<RefCell<Vec<oneshot::Sender<()>>>> = Rc::default();
        let kept = gates.clone();
        let lap_calls = Cell::new(0);
        let answer: Answer = Box::new(move |id, _| {
            if id == "fast" {
                return ready(Some((200, member_body(json!({})).into())));
            }
            lap_calls.set(lap_calls.get() + 1);
            let body = member_body(json!({ "checkedAtMs": 950 + lap_calls.get() }));
            let (sender, receiver) = oneshot::channel();
            kept.borrow_mut().push(sender);
            Box::pin(async move {
                receiver.await.unwrap();
                Some((200, body.into()))
            })
        });
        let group = group(&[member("lap", "Lap"), member("fast", "Fast")], answer);
        let own = group.clone();
        let change = |options: &mut CoverageOptions| {
            options.group = Some(own);
            options.wait = Duration::from_millis(30);
        };
        let service = Service::new(change, &all_sources(), always(report(json!({}))));
        let started = std::time::Instant::now();
        let first = service.status(false).await;
        assert!(started.elapsed() < Duration::from_secs(1));
        let list: Vec<_> = first["machines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| json!([item["machineId"], item["state"], item["checking"]]))
            .collect();
        assert_eq!(list, [json!(["m1", "ok", false]), json!(["lap", "checking", true]), json!(["fast", "ok", false])]);
        assert_eq!(first["machines"][1]["apps"], json!([]));
        service.status(true).await;
        assert_eq!(group.calls.borrow().iter().filter(|id| *id == "lap").count(), 1);
        gates.borrow_mut().remove(0).send(()).unwrap();
        settle().await;
        let state = |value: Value| json!([value["state"], value["checking"], value["checkedAtMs"]]);
        assert_eq!(state(service.machine("lap", false).await), json!(["ok", false, 951]));
        // A forced request in flight shows the last value with checking.
        assert_eq!(state(service.machine("lap", true).await), json!(["ok", true, 951]));
        gates.borrow_mut().remove(0).send(()).unwrap();
    });
}

#[test]
fn report_waits_at_most_report_wait_ms_not_wait_ms_and_gives_200_after_a_slow_check_ends() {
    run(async {
        let gate = Gate::default();
        let gates = gate.clone();
        let change = |options: &mut CoverageOptions| {
            options.wait = Duration::from_secs(5);
            options.report_wait = Duration::from_millis(30);
        };
        let run_cli: RunCli = Box::new(move |_| gated(&gates, || done(report(json!({})))));
        let service = Service::new(change, &all_sources(), run_cli);
        let started = std::time::Instant::now();
        assert_eq!(service.report().await, error(503, CHECKING));
        assert!(started.elapsed() < Duration::from_secs(1));
        open(&gate);
        let (status, body) = service.report().await;
        assert_eq!((status, body["apps"].as_array().unwrap().len(), service.count()), (200, 4, 1));
    });
}

#[test]
fn each_bridge_machine_has_its_own_expected_version_cleared_when_offline_old_checking_or_error() {
    run(async {
        let reply = Rc::new(RefCell::new((200, member_body(json!({ "expectedVersion": "0.8.0" })))));
        let next = reply.clone();
        let answer: Answer = Box::new(move |_, _| {
            let (status, body) = next.borrow().clone();
            ready(Some((status, body.into())))
        });
        let group = group(&[member("studio", "studio")], answer);
        let service = Service::with_group(&group);
        let status = service.status(false).await;
        assert_eq!(status["machines"][0]["expectedVersion"], status["expectedVersion"]);
        assert_eq!(status["machines"][1]["expectedVersion"], "0.8.0");
        assert_eq!(service.machine("studio", false).await["expectedVersion"], "0.8.0");
        group.members.borrow_mut()[0]["online"] = false.into();
        assert_eq!(service.machine("studio", false).await["expectedVersion"], "");
        group.members.borrow_mut()[0]["online"] = true.into();
        let failed = member_body(json!({ "error": "check" }));
        for next in [(404, Value::Null), (503, Value::Null), (500, Value::Null), (200, json!({})), (200, failed)] {
            *reply.borrow_mut() = next;
            assert_eq!(service.machine("studio", true).await["expectedVersion"], "");
        }
    });
}

#[test]
fn the_refresh_after_a_machine_update_installs_only_the_apps_with_an_old_asb_bridge() {
    run(async {
        // Codex is old, the first Claude home is current, the second Claude home has no Bridge, and the OpenCode plugin has local changes.
        let codex = codex_item(json!({ "plugin": plugin(json!({ "version": "1.1.0", "versionMatches": false })) }));
        let homes =
            [claude_item(CLAUDE, json!({})), claude_item(EXTRA, json!({ "skill": "missing", "skillCurrent": false }))];
        let plugin = opencode(json!({ "plugin": "modified", "versionMatches": false }));
        let old = Service::of(report(json!({ "codex": [codex], "claudeHomes": homes, "opencode": plugin })));
        assert_eq!(states(&*old.coverage.local(false).await), ["update", "ready", "missing", "conflict"]);
        old.coverage.update_old().await.unwrap();
        let calls = old.calls.take();
        let installs: Vec<_> = calls.iter().filter(|call| call.args[0] == "install").collect();
        assert_eq!(installs.len(), 1);
        assert_eq!(installs[0].args, ["install", "--codex-home", CODEX]);
        let current = Service::of(report(json!({})));
        current.coverage.update_old().await.unwrap();
        assert_eq!(current.kinds(), ["status"]);
    });
}

/// A board with an old state asks for an install while the update waits for its check. As in 1.26.0, only the first old app gets 409.
#[test]
fn an_install_that_waits_for_the_same_check_does_not_stop_the_update_of_each_old_app() {
    run(async {
        let old = json!({ "skillCurrent": false });
        let homes = json!([claude_item(CLAUDE, old.clone()), claude_item(EXTRA, old)]);
        let status = report(json!({ "claudeHomes": homes }));
        let (gate, is_first) = (Gate::default(), Cell::new(true));
        let kept = gate.clone();
        let run_cli: RunCli = Box::new(move |_| {
            let status = done(&status);
            if is_first.replace(false) { gated(&kept, || status) } else { ready(Ok(status)) }
        });
        let service = Service::new(|_| {}, &all_sources(), run_cli);
        let (update, install) = (service.coverage.clone(), service.coverage.clone());
        let update = spawn_local(async move { update.update_old().await });
        until("the check", || gate.borrow().is_some()).await;
        let body = json!({ "sourceId": "made-up" }).into();
        let install = spawn_local(async move { install.install(&body).await });
        settle().await;
        assert_eq!(service.kinds(), ["status"]);
        open(&gate);
        assert_eq!(both(install.await.unwrap().unwrap()), error(404, "This profile has nothing to install."));
        update.await.unwrap().unwrap();
        assert_eq!(service.kinds(), ["status", "install", "status"]);
    });
}
