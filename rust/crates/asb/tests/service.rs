//! Ported baseline tests (`test/asb-service.test.mjs` rows that need no engine process) and edge-case tests for `asb::service`.
// The service and the start entry are files of a Linux desktop.
#![cfg(unix)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use asb::instance::{InstanceReply, ServiceRuntime};
use asb::service::{
    AUTOSTART_MARKER, AutostartMode, BoxFuture, NodeChoice, SESSION_UNIT_MARKER, ServiceOptions, UNIT_MARKER,
    UnitOptions, autostart_entry, autostart_mode, autostart_path, main as service_main, parse_engine_environment,
    service_unit, session_restart_reason, session_unit_path, should_start_tray, unit_path,
};
use asb_core::js;
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOptions, RunOutput};
use tokio::task::LocalSet;

const TOKEN_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TOKEN_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn run_local<F: std::future::Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = LocalSet::new();
    local.block_on(&runtime, future)
}

fn env_with(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

fn chmod(path: impl AsRef<Path>, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

struct FakeSystemctl {
    manager: bool,
    target: &'static str,
    fail_on: Option<&'static str>,
    is_active_service: Result<&'static str, (i32, &'static str)>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl FakeSystemctl {
    fn systemd() -> Self {
        Self {
            manager: true,
            target: "active",
            fail_on: None,
            is_active_service: Ok("active\n"),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn xdg() -> Self {
        Self { manager: false, ..Self::systemd() }
    }

    fn run(&self, program: &str, args: &[&str], _options: &RunOptions) -> Result<RunOutput, RunError> {
        let mut row = vec![program.to_owned()];
        row.extend(args.iter().map(|s| (*s).to_owned()));
        self.calls.lock().unwrap().push(row);

        if let Some(fail) = self.fail_on
            && args.get(1) == Some(&fail)
        {
            return Err(RunError {
                message: "Synthetic systemctl failure\nsecond line".to_owned(),
                exit_code: Some(1),
                ..RunError::default()
            });
        }
        if args.get(1) == Some(&"show-environment") && !self.manager {
            return Err(RunError { message: "No user manager".to_owned(), exit_code: Some(1), ..RunError::default() });
        }
        if args.get(1) == Some(&"is-active") && args.get(2) == Some(&"graphical-session.target") {
            if self.target != "active" {
                return Err(RunError {
                    message: "inactive".to_owned(),
                    exit_code: Some(3),
                    stdout: format!("{}\n", self.target),
                    ..RunError::default()
                });
            }
            return Ok(RunOutput { stdout: "active\n".to_owned(), stderr: String::new() });
        }
        if args.get(1) == Some(&"is-active") && args.get(2) == Some(&"asb.service") {
            return match self.is_active_service {
                Ok(stdout) => Ok(RunOutput { stdout: stdout.to_owned(), stderr: String::new() }),
                Err((code, stdout)) => Err(RunError {
                    message: "inactive".to_owned(),
                    exit_code: Some(code),
                    stdout: stdout.to_owned(),
                    ..RunError::default()
                }),
            };
        }
        Ok(RunOutput::default())
    }

    fn args_list(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().iter().map(|c| c[1..].to_vec()).collect()
    }
}

struct ModeFixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    env: Env,
    launcher: PathBuf,
    node: PathBuf,
}

impl ModeFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_path_buf();
        let launcher = home.join("fake-asb");
        fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
        let node = home.join("fake-node");
        fs::write(&node, "#!/bin/sh\nexit 0\n").unwrap();
        chmod(&launcher, 0o755);
        chmod(&node, 0o755);
        let env = env_with(&[
            ("HOME", home.to_str().unwrap()),
            ("XDG_CONFIG_HOME", home.join("config").to_str().unwrap()),
            ("XDG_RUNTIME_DIR", home.join("runtime").to_str().unwrap()),
            ("XDG_CURRENT_DESKTOP", "XFCE"),
        ]);
        Self { _temp: temp, home, env, launcher, node }
    }
}

#[test]
fn service_unit_and_autostart_entry_validate_executables_and_omit_or_keep_asb_node() {
    let f = ModeFixture::new();
    let launcher_str = f.launcher.to_str().unwrap();
    let node_str = f.node.to_str().unwrap();

    // With explicit Node: includes Environment=ASB_NODE and env ASB_NODE.
    let unit = service_unit(&UnitOptions {
        node: NodeChoice::Explicit(node_str),
        default_launcher: Some(launcher_str),
        ..UnitOptions::default()
    })
    .unwrap();
    assert!(unit.starts_with(&format!("{UNIT_MARKER}\n")));
    assert!(unit.contains(&format!("ConditionFileIsExecutable={launcher_str}\n")));
    assert!(unit.contains(&format!("Environment=ASB_NODE={node_str}\n")));
    assert!(unit.contains(&format!("ExecStart={launcher_str} service run\n")));
    assert!(unit.contains("KillMode=process\n"));
    assert!(unit.contains("Restart=on-failure\n"));

    let entry = autostart_entry(&UnitOptions {
        node: NodeChoice::Explicit(node_str),
        default_launcher: Some(launcher_str),
        ..UnitOptions::default()
    })
    .unwrap();
    assert!(entry.contains(&format!("Exec=env ASB_NODE={node_str} {launcher_str} engine start\n")));
    assert!(entry.contains(&format!("TryExec={launcher_str}\n")));

    // Without Node (NodeChoice::Omit): omits ASB_NODE cleanly in both unit and autostart entry.
    let unit_no_node = service_unit(&UnitOptions {
        node: NodeChoice::Omit,
        default_launcher: Some(launcher_str),
        ..UnitOptions::default()
    })
    .unwrap();
    assert!(!unit_no_node.contains("ASB_NODE"));
    assert!(unit_no_node.contains(&format!("Type=simple\nExecStart={launcher_str} service run\n")));

    let entry_no_node = autostart_entry(&UnitOptions {
        node: NodeChoice::Omit,
        default_launcher: Some(launcher_str),
        ..UnitOptions::default()
    })
    .unwrap();
    assert!(!entry_no_node.contains("ASB_NODE"));
    assert!(entry_no_node.contains(&format!("Exec={launcher_str} engine start\n")));

    // Bad paths are rejected with exact messages.
    for bad in [
        "relative/node",
        "/bad space/node",
        "/bad$var/node",
        "/bad%p/node",
        "/bad\"q/node",
        "/bad\\b/node",
        "/bad\n/node",
    ] {
        let err = service_unit(&UnitOptions {
            node: NodeChoice::Explicit(bad),
            default_launcher: Some(launcher_str),
            ..UnitOptions::default()
        })
        .unwrap_err();
        assert!(err.to_string().contains("The Node executable path must be absolute"), "{bad}: {err}");
    }
    // The same check for the launcher, with a file that exists.
    for bad in ["with space", "with\nnewline", "quote\"", "quote'", "percent%", "back\\slash", "dollar$"] {
        let file = f.home.join(bad);
        fs::copy(&f.launcher, &file).unwrap();
        let file = file.to_str().unwrap();
        let options = |node, launcher_executable| UnitOptions {
            node,
            launcher_executable,
            default_launcher: Some(launcher_str),
            ..UnitOptions::default()
        };
        for options in [options(NodeChoice::Omit, Some(file)), options(NodeChoice::Explicit(file), None)] {
            let error = service_unit(&options).unwrap_err().to_string();
            assert!(error.contains("path must be absolute"), "{bad}: {error}");
        }
    }
    // A launcher through a link keeps the path of the link, and a folder is no program.
    let link = f.home.join("asb-link");
    std::os::unix::fs::symlink(&f.launcher, &link).unwrap();
    let linked = UnitOptions { node: NodeChoice::Omit, launcher_executable: link.to_str(), ..UnitOptions::default() };
    let linked = service_unit(&UnitOptions { default_launcher: Some(launcher_str), ..linked }).unwrap();
    assert!(linked.contains(&format!("ExecStart={} service run\n", link.display())), "{linked}");
    let folder = service_unit(&UnitOptions {
        node: NodeChoice::Explicit(f.home.to_str().unwrap()),
        default_launcher: Some(launcher_str),
        ..UnitOptions::default()
    });
    assert_eq!(folder.unwrap_err().to_string(), "The Node executable must be an executable file.");

    let missing = f.home.join("does-not-exist");
    let err = service_unit(&UnitOptions {
        node: NodeChoice::Explicit(missing.to_str().unwrap()),
        default_launcher: Some(launcher_str),
        ..UnitOptions::default()
    })
    .unwrap_err();
    assert_eq!(err.to_string(), "The Node executable must be an executable file.");
}

#[test]
fn parse_engine_environment_and_session_restart_reason_and_should_start_tray() {
    let parsed =
        parse_engine_environment("HOME=/u\0DISPLAY=:1\0XAUTHORITY=/tmp/a=b\0OTHER=1\0WAYLAND_DISPLAY=wayland-0\0");
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed["DISPLAY"], ":1");
    assert_eq!(parsed["WAYLAND_DISPLAY"], "wayland-0");
    assert_eq!(parsed["XAUTHORITY"], "/tmp/a=b");

    let mut mgr = BTreeMap::new();
    let mut eng = BTreeMap::new();
    mgr.insert("DISPLAY".into(), ":1".into());
    mgr.insert("WAYLAND_DISPLAY".into(), "w1".into());
    eng.insert("DISPLAY".into(), ":0".into());
    assert_eq!(session_restart_reason(&mgr, &eng, true, false), "DISPLAY changed");
    eng.insert("DISPLAY".into(), ":1".into());
    assert_eq!(session_restart_reason(&mgr, &eng, true, false), "WAYLAND_DISPLAY changed");
    eng.insert("WAYLAND_DISPLAY".into(), "w1".into());
    assert_eq!(session_restart_reason(&mgr, &eng, true, false), "tray not running");
    assert_eq!(session_restart_reason(&mgr, &eng, true, true), "");
    assert_eq!(session_restart_reason(&mgr, &eng, false, false), "");

    let values = |display: &str, wayland: &str, authority: &str| {
        let pairs = [("DISPLAY", display), ("WAYLAND_DISPLAY", wayland), ("XAUTHORITY", authority)];
        pairs.map(|(name, value)| (name.to_owned(), value.to_owned())).into_iter().collect::<BTreeMap<_, _>>()
    };
    let same = values(":1", "wayland-0", "/run/xauth");
    let reason = |other: &BTreeMap<_, _>| session_restart_reason(&same, other, true, false);
    // The first key that changed counts, and then the tray.
    assert_eq!(reason(&values(":0", "wayland-1", "/old")), "DISPLAY changed");
    assert_eq!(reason(&values(":1", "", "/old")), "WAYLAND_DISPLAY changed");
    assert_eq!(reason(&values(":1", "wayland-0", "/old")), "XAUTHORITY changed");
    assert_eq!(reason(&same), "tray not running");
    // An empty value is equal to a missing one, on both sides.
    let (empty, none) = (values("", "", ""), BTreeMap::new());
    assert_eq!(session_restart_reason(&empty, &none, false, false), "");
    assert_eq!(session_restart_reason(&none, &empty, false, false), "");

    let bus = env_with(&[("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1/bus")]);
    assert!(should_start_tray(&bus, Platform::Linux));
    assert!(!should_start_tray(&bus, Platform::Windows));
    assert!(!should_start_tray(&Env::new(), Platform::Linux));
    let off = env_with(&[("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1/bus"), ("ASB_TRAY", "0")]);
    assert!(!should_start_tray(&off, Platform::Linux));
}

#[test]
fn autostart_mode_detects_systemd_xdg_and_none() {
    let sc_sys = FakeSystemctl::systemd();
    let run_sys = |p: &str, a: &[&str], o: &RunOptions| sc_sys.run(p, a, o);
    assert_eq!(autostart_mode(&Env::new(), &run_sys), AutostartMode::Systemd);

    let mut sc_inactive = FakeSystemctl::systemd();
    sc_inactive.target = "inactive";
    let run_inactive = |p: &str, a: &[&str], o: &RunOptions| sc_inactive.run(p, a, o);
    assert_eq!(autostart_mode(&env_with(&[("XDG_CURRENT_DESKTOP", "XFCE")]), &run_inactive), AutostartMode::Xdg);
    assert_eq!(autostart_mode(&env_with(&[("DESKTOP_SESSION", "lxqt")]), &run_inactive), AutostartMode::Xdg);
    assert_eq!(autostart_mode(&Env::new(), &run_inactive), AutostartMode::None);

    let sc_xdg = FakeSystemctl::xdg();
    let run_xdg = |p: &str, a: &[&str], o: &RunOptions| sc_xdg.run(p, a, o);
    assert_eq!(autostart_mode(&env_with(&[("XDG_CURRENT_DESKTOP", "XFCE")]), &run_xdg), AutostartMode::Xdg);
    let empty = env_with(&[("XDG_CURRENT_DESKTOP", ""), ("DESKTOP_SESSION", "")]);
    for env in [Env::new(), empty] {
        assert_eq!(autostart_mode(&env, &run_xdg), AutostartMode::None);
        assert_eq!(autostart_mode(&env, &run_inactive), AutostartMode::None);
    }
}

const DETECT: [&str; 2] = ["--user show-environment", "--user is-active graphical-session.target"];
const ENABLE: [&str; 3] =
    ["--user daemon-reload", "--user enable --now asb.service", "--user enable asb-session.service"];
const DISABLE: [&str; 4] = [
    "--user disable --now asb-session.service",
    "--user daemon-reload",
    "--user disable --now asb.service",
    "--user daemon-reload",
];

/// What one command did.
struct Reply {
    result: io::Result<i32>,
    out: Vec<String>,
    /// The arguments of each `systemctl` call, and `stop` for a stop of the engine.
    calls: Vec<String>,
    starts: usize,
}

impl Reply {
    fn error(&self) -> String {
        self.result.as_ref().unwrap_err().to_string()
    }
}

impl ModeFixture {
    /// `run` of `modeFixture`: one command with a made-up `systemctl` and a made-up start, stop, and search of the engine.
    async fn run(&self, words: &[&str], systemctl: &FakeSystemctl, is_running: bool) -> Reply {
        let run_cmd = |program: &str, args: &[&str], options: &RunOptions| systemctl.run(program, args, options);
        let out = RefCell::new(Vec::new());
        let log = |line: &str| out.borrow_mut().push(line.to_owned());
        let starts = RefCell::new(0);
        let engine = || ServiceRuntime { pid: 1, port: 1, source_token: TOKEN_A.to_owned() };
        let start = |_: &Env, _: &str, _: asb_core::process::Runner<'_>| {
            *starts.borrow_mut() += 1;
            Box::pin(async move { Ok(engine()) }) as BoxFuture<'_, io::Result<ServiceRuntime>>
        };
        let find = |_: &Env| Box::pin(async move { is_running.then(engine) }) as BoxFuture<'_, Option<ServiceRuntime>>;
        let stop = |runtime: Option<ServiceRuntime>, log: &dyn Fn(&str), _: bool| {
            systemctl.calls.lock().unwrap().push(vec!["fake".to_owned(), "stop".to_owned()]);
            log(if runtime.is_some() { "ASB engine stopped." } else { "ASB engine is not running." });
            Box::pin(async { Ok(0) }) as BoxFuture<'_, io::Result<i32>>
        };
        let mut options = ServiceOptions::new(&self.env, self.home.to_str().unwrap(), Platform::Linux);
        options.run_cmd = &run_cmd;
        options.log = &log;
        options.default_launcher = self.launcher.to_str();
        options.node = NodeChoice::Explicit(self.node.to_str().unwrap());
        options.start = &start;
        options.find = Some(&find);
        options.stop = &stop;
        let result = service_main(words, &options).await;
        let calls = systemctl.args_list().iter().map(|call| call.join(" ")).collect();
        systemctl.calls.lock().unwrap().clear();
        Reply { result, out: out.take(), calls, starts: starts.take() }
    }

    /// `asb.service`, `asb-session.service`, and the autostart entry
    fn files(&self) -> [String; 3] {
        let home = self.home.to_str().unwrap();
        [unit_path(&self.env, home), session_unit_path(&self.env, home), autostart_path(&self.env, home)]
    }

    fn unit_text(&self, launcher: &str) -> String {
        format!(
            "# Generated by ASB: asb.service
[Unit]
Description=ASB (Agent Switch Board) server
After=graphical-session.target
ConditionFileIsExecutable={launcher}
StartLimitIntervalSec=60
StartLimitBurst=5

[Service]
Type=simple
Environment=ASB_NODE={}
ExecStart={launcher} service run
Restart=on-failure
RestartSec=5
# Apps that ASB opens must survive a service stop or restart.
KillMode=process

[Install]
WantedBy=graphical-session.target
",
            self.node.display()
        )
    }

    fn session_unit_text(&self, launcher: &str) -> String {
        format!(
            "# Generated by ASB: asb-session.service
[Unit]
Description=ASB engine check at the start of a desktop session
PartOf=graphical-session.target
After=graphical-session.target asb.service
ConditionFileIsExecutable={launcher}

[Service]
Type=oneshot
RemainAfterExit=yes
Environment=ASB_NODE={}
ExecStart={launcher} service session-start

[Install]
WantedBy=graphical-session.target
",
            self.node.display()
        )
    }

    fn entry_text(&self, launcher: &str) -> String {
        format!(
            "[Desktop Entry]
# Generated by ASB: engine autostart
Type=Application
TryExec={launcher}
Name=ASB engine
Comment=Starts the ASB engine for the phone and your other machines
Exec=env ASB_NODE={} {launcher} engine start
Icon=local.asb.AgentSwitchBoard
Terminal=false
NoDisplay=true
X-GNOME-Autostart-enabled=true
",
            self.node.display()
        )
    }
}

fn write(file: &str, text: &str) {
    fs::create_dir_all(Path::new(file).parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// The text of a file, or none when it is not there.
fn text_of(file: &str) -> Option<String> {
    fs::read_to_string(file).ok()
}

fn mode_of(file: &str) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::symlink_metadata(file).unwrap().permissions().mode() & 0o777
}

fn starts_at_login(launcher: &str) -> String {
    format!(
        "ASB starts at login through XDG autostart. Window managers without XDG autostart must run: {launcher} engine start"
    )
}

/// `asb-service.test.mjs` 206
#[test]
fn an_install_writes_both_units_over_an_old_one_and_an_uninstall_disables_and_deletes_them() {
    run_local(async {
        let f = ModeFixture::new();
        let launcher = f.launcher.to_str().unwrap();
        let [unit, session, entry] = f.files();
        let text = f.unit_text(launcher);
        write(&unit, &text.replacen("After=", "PartOf=graphical-session.target\nAfter=", 1));
        let systemctl = FakeSystemctl::systemd();
        let installed = f.run(&["install"], &systemctl, false).await;
        assert_eq!(installed.result.unwrap(), 0);
        assert_eq!(text_of(&unit), Some(text));
        assert_eq!(text_of(&session), Some(f.session_unit_text(launcher)));
        assert_eq!((mode_of(&unit), mode_of(&session)), (0o644, 0o644));
        assert_eq!(installed.calls, [&DETECT[..], &ENABLE].concat());
        // With no engine there is no stop, and no line about it.
        assert_eq!(installed.out, ["ASB user service is installed and started."]);
        let removed = f.run(&["uninstall"], &systemctl, false).await;
        assert_eq!(removed.result.unwrap(), 0);
        assert_eq!(removed.calls, DISABLE);
        assert_eq!(removed.out, ["ASB session service is removed.", "ASB user service is removed."]);
        assert_eq!([unit, session, entry].map(|file| Path::new(&file).exists()), [false; 3]);
    });
}

/// `asb-service.test.mjs` 1039 and 1104
#[test]
fn each_change_of_the_mode_removes_the_files_of_the_other_mode() {
    run_local(async {
        let f = ModeFixture::new();
        let launcher = f.launcher.to_str().unwrap();
        let [unit, session, entry] = f.files();
        // A second install replaces the entry in place.
        for _ in 0..2 {
            let xdg = f.run(&["install"], &FakeSystemctl::xdg(), false).await;
            assert_eq!((xdg.result.unwrap(), xdg.starts), (0, 1));
            assert_eq!(xdg.out, [starts_at_login(launcher)]);
            assert_eq!(xdg.calls, DETECT[..1]);
            assert_eq!(text_of(&entry), Some(f.entry_text(launcher)));
            assert_eq!(mode_of(&entry), 0o644);
        }
        let systemd = f.run(&["install"], &FakeSystemctl::systemd(), true).await;
        assert_eq!((systemd.result.unwrap(), systemd.starts), (0, 0));
        assert_eq!(systemd.calls, [&DETECT[..], &["stop"], &ENABLE].concat());
        assert!(!Path::new(&entry).exists());
        // Back again: the units go after their disable, and then the engine starts.
        let back = f.run(&["install"], &FakeSystemctl::xdg(), false).await;
        assert_eq!((back.result.unwrap(), back.starts), (0, 1));
        assert_eq!(back.calls, [&DETECT[..1], &DISABLE].concat());
        let lines = ["ASB session service is removed.", "ASB user service is removed."].map(str::to_owned);
        assert_eq!(back.out, [&lines[..], &[starts_at_login(launcher)]].concat());
        assert_eq!([&unit, &session, &entry].map(|file| Path::new(file).exists()), [false, false, true]);
        let again = f.run(&["install"], &FakeSystemctl::systemd(), false).await;
        assert_eq!(again.calls, [&DETECT[..], &ENABLE].concat());
        assert_eq!(again.out, ["ASB XDG autostart entry is removed.", "ASB user service is installed and started."]);
    });
}

/// `asb-service.test.mjs` 188 and 1089
#[test]
fn the_installed_launcher_goes_into_the_units_the_entry_and_the_last_line() {
    run_local(async {
        let mut f = ModeFixture::new();
        let command = f.home.join("usr-bin-asb").to_str().unwrap().to_owned();
        fs::copy(&f.launcher, &command).unwrap();
        f.env.insert("ASB_INSTALLED_LAUNCHER".to_owned(), command.clone());
        let [unit, session, entry] = f.files();
        f.run(&["install"], &FakeSystemctl::systemd(), false).await.result.unwrap();
        assert_eq!(text_of(&unit), Some(f.unit_text(&command)));
        assert_eq!(text_of(&session), Some(f.session_unit_text(&command)));
        let xdg = f.run(&["install"], &FakeSystemctl::xdg(), false).await;
        assert_eq!(text_of(&entry), Some(f.entry_text(&command)));
        assert_eq!(xdg.out.last(), Some(&starts_at_login(&command)));
    });
}

/// `asb-service.test.mjs` 1122: the order of the board status, the `disable`, the stop, and the start, and the engine that runs at each of them. The part
/// of the board (`followEngine`) has its tests in the board.
#[test]
fn a_change_of_the_mode_hands_an_open_board_to_the_next_engine() {
    let cases = [
        ("install", "xdg", "systemd"),
        ("install", "systemd", "xdg"),
        ("uninstall", "systemd", "detached"),
        ("uninstall", "xdg", "detached"),
    ];
    for (command, before, after) in cases {
        for is_open in [true, false] {
            run_local(async {
                let name = format!("{command} {before} {after} {is_open}");
                let f = ModeFixture::new();
                let first = if before == "systemd" { FakeSystemctl::systemd() } else { FakeSystemctl::xdg() };
                f.run(&["install"], &first, false).await.result.unwrap();
                let old = ServiceRuntime { pid: 10, port: 1111, source_token: TOKEN_A.to_owned() };
                let next = ServiceRuntime { pid: 20, port: 2222, source_token: TOKEN_B.to_owned() };
                // The runner is `Sync`.
                let running = Mutex::new(Some(old.clone()));
                let events = Mutex::new(Vec::new());
                let mut manager = FakeSystemctl::systemd();
                manager.target = if after == "systemd" { "active" } else { "inactive" };
                let run_cmd = |program: &str, args: &[&str], options: &RunOptions| {
                    let reply = manager.run(program, args, options);
                    match args.join(" ").as_str() {
                        "--user disable --now asb.service" => {
                            events.lock().unwrap().push("disable engine");
                            *running.lock().unwrap() = None;
                        }
                        "--user enable --now asb.service" => {
                            events.lock().unwrap().push("enable engine");
                            assert_eq!(running.lock().unwrap().replace(next.clone()), None, "{name}");
                        }
                        _ => {}
                    }
                    reply
                };
                let find = |_: &Env| {
                    let running = running.lock().unwrap().clone();
                    Box::pin(async { running }) as BoxFuture<'_, Option<ServiceRuntime>>
                };
                let request = |runtime: &ServiceRuntime, route: &str| {
                    assert_eq!((runtime, route), (&old, "/api/agent/status"), "{name}");
                    events.lock().unwrap().push("board status");
                    let clients = if is_open { r#"[{"clientId":"board"}]"# } else { "[]" };
                    let body = js::parse_lossless(&format!(r#"{{"ui":{{"clients":{clients}}}}}"#)).unwrap();
                    Box::pin(async { Ok(InstanceReply { status_code: 200, body }) })
                        as BoxFuture<'_, io::Result<InstanceReply>>
                };
                let stop = |runtime: Option<ServiceRuntime>, _: &dyn Fn(&str), follow: bool| {
                    assert_eq!(runtime.as_ref(), Some(&old), "{name}");
                    events.lock().unwrap().push(if follow { "handoff stop" } else { "quit stop" });
                    *running.lock().unwrap() = None;
                    Box::pin(async { Ok(0) }) as BoxFuture<'_, io::Result<i32>>
                };
                let start = |_: &Env, _: &str, _: asb_core::process::Runner<'_>| {
                    events.lock().unwrap().push("start engine");
                    assert_eq!(running.lock().unwrap().replace(next.clone()), None, "{name}");
                    let next = next.clone();
                    Box::pin(async { Ok(next) }) as BoxFuture<'_, io::Result<ServiceRuntime>>
                };
                let mut options = ServiceOptions::new(&f.env, f.home.to_str().unwrap(), Platform::Linux);
                options.run_cmd = &run_cmd;
                options.log = &|_| {};
                options.default_launcher = f.launcher.to_str();
                options.node = NodeChoice::Omit;
                options.find = Some(&find);
                options.request = Some(&request);
                options.stop = &stop;
                options.start = &start;
                assert_eq!(service_main(&[command], &options).await.unwrap(), 0, "{name}");
                let goes_on = command == "install" || is_open;
                let mut expected = if command == "uninstall" { vec!["board status"] } else { Vec::new() };
                expected.push(match before {
                    "systemd" => "disable engine",
                    _ if goes_on => "handoff stop",
                    _ => "quit stop",
                });
                if after == "systemd" {
                    expected.push("enable engine");
                } else if goes_on {
                    expected.push("start engine");
                }
                assert_eq!(*events.lock().unwrap(), expected, "{name}");
                assert_eq!(*running.lock().unwrap(), goes_on.then(|| next.clone()), "{name}");
            });
        }
    }
}

/// `asb-service.test.mjs` 366 and 1184
#[test]
fn foreign_files_stay_and_stop_only_the_install_of_their_own_mode() {
    const FOREIGN_ENTRY: &str = "[Desktop Entry]\nExec=/bin/true\n";
    const FOREIGN_UNIT: &str = "[Service]\nExecStart=/bin/true\n";
    run_local(async {
        let mut f = ModeFixture::new();
        let [unit, session, entry] = f.files();
        write(&entry, FOREIGN_ENTRY);
        for (words, systemctl) in [("install", FakeSystemctl::xdg()), ("uninstall", FakeSystemctl::systemd())] {
            let reply = f.run(&[words], &systemctl, false).await;
            assert_eq!(reply.error(), format!("ASB kept an unrelated autostart file: {entry}"));
            assert_eq!(reply.starts, 0);
        }
        // The systemd mode keeps the foreign entry with no error, and stops the engine before the enable.
        let systemd = f.run(&["install"], &FakeSystemctl::systemd(), true).await;
        assert_eq!(systemd.result.unwrap(), 0);
        assert_eq!(systemd.out, ["ASB engine stopped.", "ASB user service is installed and started."]);
        assert_eq!(systemd.calls, [&DETECT[..], &["stop"], &ENABLE].concat());
        assert_eq!(text_of(&entry).as_deref(), Some(FOREIGN_ENTRY));
        // One foreign unit stops both commands, and the unit of ASB stays.
        fs::remove_file(&entry).unwrap();
        write(&session, FOREIGN_UNIT);
        let prior = text_of(&unit);
        for (words, calls) in [("install", &DETECT[..]), ("uninstall", &[])] {
            let reply = f.run(&[words], &FakeSystemctl::systemd(), false).await;
            assert_eq!(reply.error(), format!("ASB kept an unrelated service file: {session}"));
            assert_eq!(reply.calls, calls);
            assert_eq!(text_of(&unit), prior);
        }
        // The XDG mode keeps foreign units with no error, and disables nothing.
        write(&unit, FOREIGN_UNIT);
        let xdg = f.run(&["install"], &FakeSystemctl::xdg(), false).await;
        assert_eq!((xdg.result.unwrap(), xdg.starts), (0, 1));
        assert_eq!(xdg.calls, DETECT[..1]);
        assert_eq!(
            [&unit, &session].map(|file| text_of(file)),
            [Some(FOREIGN_UNIT.to_owned()), Some(FOREIGN_UNIT.to_owned())]
        );
        assert!(Path::new(&entry).exists());
        // The target of a link stays, for the entry and for a unit.
        let other = f.home.join("other").to_str().unwrap().to_owned();
        write(&other, "Keep this file.");
        for (file, systemctl) in [(&entry, FakeSystemctl::xdg()), (&unit, FakeSystemctl::systemd())] {
            fs::remove_file(file).unwrap();
            std::os::unix::fs::symlink(&other, file).unwrap();
            let error = f.run(&["install"], &systemctl, false).await.error();
            assert!(error.contains("linked or non-file path"), "{error}");
            assert_eq!(text_of(&other).as_deref(), Some("Keep this file."));
        }
        // A `systemctl` that fails stops the install, and the new units stay.
        fs::remove_file(&unit).unwrap();
        fs::remove_file(&session).unwrap();
        let mut systemctl = FakeSystemctl::systemd();
        systemctl.fail_on = Some("daemon-reload");
        let failed = f.run(&["install"], &systemctl, false).await;
        assert!(failed.error().starts_with("Synthetic systemctl failure"), "{}", failed.error());
        assert_eq!(failed.calls, [&DETECT[..], &ENABLE[..1]].concat());
        assert!(text_of(&unit).unwrap().starts_with(UNIT_MARKER));
        // A failed `disable` keeps the units, and the engine still starts.
        fs::remove_file(&entry).unwrap();
        let mut systemctl = FakeSystemctl::xdg();
        systemctl.fail_on = Some("disable");
        let kept = f.run(&["install"], &systemctl, false).await;
        assert_eq!((kept.result.unwrap(), kept.starts), (0, 1));
        assert_eq!(
            kept.out[..2],
            [&session, &unit].map(|file| format!("ASB kept {file}: systemctl --user disable failed."))
        );
        assert!([&unit, &session, &entry].iter().all(|file| Path::new(file).exists()));
        let mut systemctl = FakeSystemctl::systemd();
        systemctl.is_active_service = Err((3, "inactive\n"));
        let stopped = f.run(&["status"], &systemctl, false).await;
        assert_eq!(stopped.result.unwrap(), 3);
        assert_eq!(stopped.out, ["inactive", "Runtime file: missing or invalid."]);
        f.env.insert("XDG_CONFIG_HOME".to_owned(), "relative".to_owned());
        for word in ["install", "uninstall"] {
            let refused = f.run(&[word], &FakeSystemctl::systemd(), false).await;
            assert_eq!(refused.error(), "XDG_CONFIG_HOME must be an absolute folder.");
        }
    });
}

/// `asb-service.test.mjs` 389 and 1224
#[test]
fn wrong_words_and_no_desktop_session_change_nothing() {
    run_local(async {
        let mut f = ModeFixture::new();
        for words in [&[][..], &["unknown"], &["install", "--extra"]] {
            let systemctl = FakeSystemctl::systemd();
            let run_cmd = |program: &str, args: &[&str], options: &RunOptions| systemctl.run(program, args, options);
            let errors = RefCell::new(Vec::new());
            let log_error = |line: &str| errors.borrow_mut().push(line.to_owned());
            let mut options = ServiceOptions::new(&f.env, f.home.to_str().unwrap(), Platform::Linux);
            options.run_cmd = &run_cmd;
            options.log_error = &log_error;
            assert_eq!(service_main(words, &options).await.unwrap(), 2, "{words:?}");
            assert_eq!(errors.take(), ["Usage: asb service run|install|uninstall|status|session-start"]);
            assert_eq!(systemctl.args_list(), Vec::<Vec<String>>::new());
        }
        f.env.shift_remove("XDG_CURRENT_DESKTOP");
        let refused = f.run(&["install"], &FakeSystemctl::xdg(), false).await;
        let launcher = f.launcher.display();
        assert_eq!((refused.result.unwrap(), refused.starts), (1, 0));
        assert_eq!(
            refused.out,
            [format!(
                "No desktop session was found. Run asb service install from your desktop session, or run {launcher} engine start after you log in."
            )]
        );
        assert_eq!(refused.calls, DETECT[..1]);
        assert!(!f.home.join("config").exists());
        let running = f.run(&["status"], &FakeSystemctl::xdg(), true).await;
        assert_eq!(running.result.unwrap(), 0);
        assert_eq!(running.out, ["No desktop session was found.", "Engine: running"]);
    });
}

/// `asb-service.test.mjs` 311, 317, 324, and 339: the calls, the files of `/proc` that it reads, and their order
#[test]
fn session_start_reads_only_the_files_that_it_needs() {
    const SHOW: &str = "--user show -p MainPID --value asb.service";
    const RESTART: &str = "--user try-restart asb.service";
    const EQUAL: &str = "DISPLAY=:1\nXAUTHORITY=/tmp/x=a\nDBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1/bus\n";
    const FILES: [(&str, &str); 5] = [
        ("/proc/42/environ", "DISPLAY=:1\0XAUTHORITY=/tmp/x=a\0"),
        ("/proc/42/task/42/children", "44 "),
        ("/proc/44/cmdline", "node\0other.mjs\0"),
        ("/proc/42/task/43/children", "45 "),
        ("/proc/45/cmdline", "/opt/asb/bin/asb-tray\0"),
    ];
    let with_tray = [&["/proc/42/environ", "/proc/42/task"][..], &FILES.map(|(file, _)| file)[1..]].concat();
    let no_tray = format!("{EQUAL}ASB_TRAY=0\n");
    let all = [SHOW, DETECT[0], RESTART];
    let environ = &["/proc/42/environ"][..];
    type Texts<'a> = &'a [&'a str];
    type Files<'a> = &'a [(&'a str, &'a str)];
    // The main process, the manager environment, the files, the calls, the files that it reads, and the reason of a restart
    let cases: [(&str, &str, Files<'_>, Texts<'_>, Texts<'_>, &str); 8] = [
        ("0\n", EQUAL, &FILES, &all[..1], &[], ""),
        ("42\n", "DISPLAY=:0\n", &FILES[..1], &all, environ, "DISPLAY changed"),
        ("42\n", EQUAL, &FILES, &all[..2], &with_tray, ""),
        ("42\n", &no_tray, &FILES, &all[..2], environ, ""),
        // An engine environment that nobody can read counts as an empty one.
        ("42\n", "DISPLAY=:1\n", &[], &all, environ, "DISPLAY changed"),
        ("42\n", "DISPLAY=\n", &[], &all[..2], environ, ""),
        ("42\n", "", &[], &all[..2], environ, ""),
        ("42\n", "XAUTHORITY=/b\n", &[], &all, environ, "XAUTHORITY changed"),
    ];
    let f = ModeFixture::new();
    for (main_pid, manager, files, calls, reads, reason) in cases {
        let seen = Mutex::new(Vec::new());
        let run_cmd = |_: &str, args: &[&str], _: &RunOptions| -> Result<RunOutput, RunError> {
            seen.lock().unwrap().push(args.join(" "));
            let stdout = if args[1] == "show" { main_pid } else { manager };
            Ok(RunOutput { stdout: stdout.to_owned(), stderr: String::new() })
        };
        let read = RefCell::new(Vec::new());
        let read_file = |file: &str| {
            read.borrow_mut().push(file.to_owned());
            let text = files.iter().find(|(name, _)| *name == file).map(|(_, text)| (*text).to_owned());
            text.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        };
        let read_dir = |folder: &str| {
            read.borrow_mut().push(folder.to_owned());
            Ok(vec!["42".to_owned(), "43".to_owned()])
        };
        let out = RefCell::new(Vec::new());
        let log = |line: &str| out.borrow_mut().push(line.to_owned());
        let mut options = ServiceOptions::new(&f.env, f.home.to_str().unwrap(), Platform::Linux);
        options.run_cmd = &run_cmd;
        options.log = &log;
        options.read_file = Some(&read_file);
        options.read_dir = Some(&read_dir);
        assert_eq!(run_local(service_main(&["session-start"], &options)).unwrap(), 0);
        assert_eq!((&*seen.lock().unwrap(), &*read.borrow()), (&to_texts(calls), &to_texts(reads)), "{manager:?}");
        let line = format!("ASB restarts its engine for the new desktop session: {reason}.");
        assert_eq!(out.take(), if reason.is_empty() { Vec::new() } else { vec![line] }, "{manager:?}");
    }
}

fn to_texts(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}
