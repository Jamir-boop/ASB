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
    disable_fails: bool,
    fail_on: Option<&'static str>,
    is_active_service: Result<&'static str, (i32, &'static str)>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl FakeSystemctl {
    fn systemd() -> Self {
        Self {
            manager: true,
            target: "active",
            disable_fails: false,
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
        if args.get(1) == Some(&"disable") && self.disable_fails {
            return Err(RunError { message: "No user manager".to_owned(), exit_code: Some(1), ..RunError::default() });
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
fn session_start_checks_main_pid_display_quoting_both_tray_names_and_errors() {
    run_local(async {
        let f = ModeFixture::new();
        let home = f.home.to_str().unwrap();

        // Invalid MainPID values do nothing beyond `show -p MainPID`.
        for bad_pid in ["", "0\n", "-1", "1.5", "1e2", "42x"] {
            let calls = Mutex::new(Vec::<Vec<String>>::new());
            let runner = |_: &str, args: &[&str], _: &RunOptions| -> Result<RunOutput, RunError> {
                calls.lock().unwrap().push(args.iter().map(|s| (*s).to_owned()).collect());
                Ok(RunOutput { stdout: bad_pid.to_owned(), stderr: String::new() })
            };
            let out = RefCell::new(Vec::<String>::new());
            let log = |line: &str| out.borrow_mut().push(line.to_owned());
            let mut opts = ServiceOptions::new(&f.env, home, Platform::Linux);
            opts.run_cmd = &runner;
            opts.log = &log;
            assert_eq!(service_main(&["session-start"], &opts).await.unwrap(), 0);
            assert_eq!(calls.lock().unwrap().len(), 1);
            assert!(out.borrow().is_empty());
        }

        // Keeps shell-quoted values as-is, triggers try-restart on mismatch.
        for mgr_env in ["DISPLAY=:1\n", "DISPLAY=$':0'\n"] {
            let calls = Mutex::new(Vec::<Vec<String>>::new());
            let runner = |_: &str, args: &[&str], _: &RunOptions| -> Result<RunOutput, RunError> {
                calls.lock().unwrap().push(args.iter().map(|s| (*s).to_owned()).collect());
                let stdout = match args.get(1).copied() {
                    Some("show") => "42\n",
                    Some("show-environment") => mgr_env,
                    _ => "",
                };
                Ok(RunOutput { stdout: stdout.to_owned(), stderr: String::new() })
            };
            let read_file = |path: &str| -> io::Result<String> {
                if path == "/proc/42/environ" {
                    Ok("DISPLAY=:0\0".to_owned())
                } else {
                    Err(io::Error::from(io::ErrorKind::NotFound))
                }
            };
            let out = RefCell::new(Vec::<String>::new());
            let log = |line: &str| out.borrow_mut().push(line.to_owned());
            let mut opts = ServiceOptions::new(&f.env, home, Platform::Linux);
            opts.run_cmd = &runner;
            opts.log = &log;
            opts.read_file = Some(&read_file);
            assert_eq!(service_main(&["session-start"], &opts).await.unwrap(), 0);
            assert_eq!(calls.lock().unwrap().len(), 3);
            assert_eq!(*out.borrow(), vec!["ASB restarts its engine for the new desktop session: DISPLAY changed."]);
        }

        // Accepts BOTH 1.26.0 `asb-tray.py` and 2.0.0 `asb-tray`, and keeps the baseline bug where any read failure returns false.
        for tray_cmd in ["python3\0/opt/asb/scripts/asb-tray.py\0", "/opt/asb/bin/asb-tray\0"] {
            let calls = Mutex::new(Vec::<Vec<String>>::new());
            let runner = |_: &str, args: &[&str], _: &RunOptions| -> Result<RunOutput, RunError> {
                calls.lock().unwrap().push(args.iter().map(|s| (*s).to_owned()).collect());
                let stdout = match args.get(1).copied() {
                    Some("show") => "42\n",
                    Some("show-environment") => {
                        "DISPLAY=:1\nXAUTHORITY=/tmp/x=a\nDBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1/bus\n"
                    }
                    _ => "",
                };
                Ok(RunOutput { stdout: stdout.to_owned(), stderr: String::new() })
            };
            let read_dir = |_: &str| Ok(vec!["42".to_owned(), "43".to_owned()]);
            let read_file = |path: &str| -> io::Result<String> {
                match path {
                    "/proc/42/environ" => Ok("DISPLAY=:1\0XAUTHORITY=/tmp/x=a\0".to_owned()),
                    "/proc/42/task/42/children" => Ok("44 ".to_owned()),
                    "/proc/44/cmdline" => Ok("node\0other.mjs\0".to_owned()),
                    "/proc/42/task/43/children" => Ok("45 ".to_owned()),
                    "/proc/45/cmdline" => Ok(tray_cmd.to_owned()),
                    _ => Err(io::Error::from(io::ErrorKind::NotFound)),
                }
            };
            let out = RefCell::new(Vec::<String>::new());
            let log = |line: &str| out.borrow_mut().push(line.to_owned());
            let mut opts = ServiceOptions::new(&f.env, home, Platform::Linux);
            opts.run_cmd = &runner;
            opts.log = &log;
            opts.read_file = Some(&read_file);
            opts.read_dir = Some(&read_dir);
            assert_eq!(service_main(&["session-start"], &opts).await.unwrap(), 0);
            assert_eq!(calls.lock().unwrap().len(), 2);
            assert!(out.borrow().is_empty());

            // Baseline bug: missing child 46 AFTER tray child 45 causes hasTray=false -> restart!
            let read_file_missing = |path: &str| -> io::Result<String> {
                if path == "/proc/42/task/43/children" { Ok("45 46 ".to_owned()) } else { read_file(path) }
            };
            opts.read_file = Some(&read_file_missing);
            calls.lock().unwrap().clear();
            out.borrow_mut().clear();
            assert_eq!(service_main(&["session-start"], &opts).await.unwrap(), 0);
            assert_eq!(calls.lock().unwrap().len(), 3);
            assert_eq!(*out.borrow(), vec!["ASB restarts its engine for the new desktop session: tray not running."]);
        }

        // Failed systemctl logs only the first line and returns 1.
        let mut sc = FakeSystemctl::systemd();
        sc.fail_on = Some("show");
        let runner = |p: &str, a: &[&str], o: &RunOptions| sc.run(p, a, o);
        let out = RefCell::new(Vec::<String>::new());
        let log = |line: &str| out.borrow_mut().push(line.to_owned());
        let mut opts = ServiceOptions::new(&f.env, home, Platform::Linux);
        opts.run_cmd = &runner;
        opts.log = &log;
        assert_eq!(service_main(&["session-start"], &opts).await.unwrap(), 1);
        assert_eq!(*out.borrow(), vec!["ASB service: Synthetic systemctl failure"]);
    });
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

#[test]
fn install_uninstall_mode_switches_and_exact_systemctl_order() {
    run_local(async {
        let f = ModeFixture::new();
        let home = f.home.to_str().unwrap();
        let launcher = f.launcher.to_str().unwrap();
        let node = f.node.to_str().unwrap();
        let unit = unit_path(&f.env, home);
        let session = session_unit_path(&f.env, home);
        let entry = autostart_path(&f.env, home);

        // 1. XDG install writes autostart entry and starts engine.
        let sc = FakeSystemctl::xdg();
        let runner = |p: &str, a: &[&str], o: &RunOptions| sc.run(p, a, o);
        let starts = RefCell::new(0usize);
        let start_fn = |_env: &Env, _: &str, _run: asb_core::process::Runner<'_>| {
            *starts.borrow_mut() += 1;
            Box::pin(async { Ok(ServiceRuntime { pid: 1, port: 1, source_token: TOKEN_A.to_owned() }) })
                as BoxFuture<'_, io::Result<ServiceRuntime>>
        };
        let out = RefCell::new(Vec::<String>::new());
        let log = |line: &str| out.borrow_mut().push(line.to_owned());
        let mut opts = ServiceOptions::new(&f.env, home, Platform::Linux);
        opts.run_cmd = &runner;
        opts.log = &log;
        opts.default_launcher = Some(launcher);
        opts.node = NodeChoice::Explicit(node);
        opts.start = &start_fn;
        assert_eq!(service_main(&["install"], &opts).await.unwrap(), 0);
        assert_eq!(*starts.borrow(), 1);
        assert_eq!(
            *out.borrow(),
            vec![format!(
                "ASB starts at login through XDG autostart. Window managers without XDG autostart must run: {launcher} engine start"
            )]
        );
        assert!(fs::read_to_string(&entry).unwrap().contains(AUTOSTART_MARKER));

        // 2. Switch to systemd: removes autostart entry, stops running engine BEFORE enable, enables both units in order.
        let sc2 = FakeSystemctl::systemd();
        let runner2 = |p: &str, a: &[&str], o: &RunOptions| sc2.run(p, a, o);
        let find_running = |_env: &Env| {
            Box::pin(async { Some(ServiceRuntime { pid: 1, port: 1, source_token: TOKEN_A.to_owned() }) })
                as BoxFuture<'_, Option<ServiceRuntime>>
        };
        let stop_fn = |rt: Option<ServiceRuntime>, log: &dyn Fn(&str), follow: bool| {
            assert!(follow);
            sc2.calls.lock().unwrap().push(vec!["fake".into(), "stop".into()]);
            log(if rt.is_some() { "ASB engine stopped." } else { "ASB engine is not running." });
            Box::pin(async { Ok(0) }) as BoxFuture<'_, io::Result<i32>>
        };
        out.borrow_mut().clear();
        opts.run_cmd = &runner2;
        opts.find = Some(&find_running);
        opts.stop = &stop_fn;
        assert_eq!(service_main(&["install"], &opts).await.unwrap(), 0);
        assert_eq!(
            *out.borrow(),
            vec![
                "ASB XDG autostart entry is removed.",
                "ASB engine stopped.",
                "ASB user service is installed and started.",
            ]
        );
        assert_eq!(
            sc2.args_list(),
            vec![
                vec!["--user", "show-environment"],
                vec!["--user", "is-active", "graphical-session.target"],
                vec!["stop"],
                vec!["--user", "daemon-reload"],
                vec!["--user", "enable", "--now", "asb.service"],
                vec!["--user", "enable", "asb-session.service"],
            ]
        );
        assert!(!Path::new(&entry).exists());
        assert!(fs::read_to_string(&unit).unwrap().starts_with(UNIT_MARKER));
        assert!(fs::read_to_string(&session).unwrap().starts_with(SESSION_UNIT_MARKER));

        // 3. Switch back to XDG when disable fails: keeps units with message, still writes entry and starts engine.
        let mut sc3 = FakeSystemctl::xdg();
        sc3.disable_fails = true;
        let runner3 = |p: &str, a: &[&str], o: &RunOptions| sc3.run(p, a, o);
        out.borrow_mut().clear();
        opts.run_cmd = &runner3;
        assert_eq!(service_main(&["install"], &opts).await.unwrap(), 0);
        assert_eq!(out.borrow()[0], format!("ASB kept {session}: systemctl --user disable failed."));
        assert_eq!(out.borrow()[1], format!("ASB kept {unit}: systemctl --user disable failed."));
        assert!(Path::new(&unit).exists());
        assert!(Path::new(&session).exists());
        assert!(Path::new(&entry).exists());

        // 4. Uninstall with an open board hands off cleanly (`follow = true`).
        let sc4 = FakeSystemctl::systemd();
        let runner4 = |p: &str, a: &[&str], o: &RunOptions| sc4.run(p, a, o);
        let req_open = |_rt: &ServiceRuntime, route: &str| {
            assert_eq!(route, "/api/agent/status");
            Box::pin(async {
                Ok(InstanceReply {
                    status_code: 200,
                    body: js::parse_lossless(r#"{"ui":{"clients":[{"clientId":"board"}]}}"#).unwrap(),
                })
            }) as BoxFuture<'_, io::Result<InstanceReply>>
        };
        let find_none = |_env: &Env| Box::pin(async { None }) as BoxFuture<'_, Option<ServiceRuntime>>;
        let handoff_started = RefCell::new(0usize);
        let start_handoff = |_env: &Env, _: &str, _run: asb_core::process::Runner<'_>| {
            *handoff_started.borrow_mut() += 1;
            Box::pin(async { Ok(ServiceRuntime { pid: 20, port: 2222, source_token: TOKEN_B.to_owned() }) })
                as BoxFuture<'_, io::Result<ServiceRuntime>>
        };
        let stop_check = |_rt: Option<ServiceRuntime>, _log: &dyn Fn(&str), follow: bool| {
            assert!(follow);
            Box::pin(async { Ok(0) }) as BoxFuture<'_, io::Result<i32>>
        };
        out.borrow_mut().clear();
        opts.run_cmd = &runner4;
        opts.request = Some(&req_open);
        opts.stop = &stop_check;
        opts.start = &start_handoff;
        assert_eq!(service_main(&["uninstall"], &opts).await.unwrap(), 0);
        assert_eq!(*handoff_started.borrow(), 1);
        assert!(!Path::new(&unit).exists());
        assert!(!Path::new(&session).exists());
        assert!(!Path::new(&entry).exists());

        // Second uninstall reports not installed.
        out.borrow_mut().clear();
        opts.find = Some(&find_none);
        assert_eq!(service_main(&["uninstall"], &opts).await.unwrap(), 0);
        assert_eq!(*out.borrow(), vec!["ASB user service is not installed."]);
    });
}

#[test]
fn status_errors_unrelated_files_symlinks_and_no_desktop_session() {
    run_local(async {
        let f = ModeFixture::new();
        let home = f.home.to_str().unwrap();
        let launcher = f.launcher.to_str().unwrap();

        // Non-Linux fails immediately.
        let opts_win = ServiceOptions::new(&f.env, home, Platform::Windows);
        assert_eq!(
            service_main(&["status"], &opts_win).await.unwrap_err().to_string(),
            "The ASB user service requires Linux."
        );

        // Bad args print usage to stderr and return 2.
        let errs = RefCell::new(Vec::<String>::new());
        let log_err = |line: &str| errs.borrow_mut().push(line.to_owned());
        let mut opts = ServiceOptions::new(&f.env, home, Platform::Linux);
        opts.log_error = &log_err;
        assert_eq!(service_main(&["bogus"], &opts).await.unwrap(), 2);
        assert_eq!(*errs.borrow(), vec!["Usage: asb service run|install|uninstall|status|session-start"]);

        // Without a desktop session and no systemd: install returns 1 without creating config dir; status returns 3.
        let mut no_desktop_env = f.env.clone();
        no_desktop_env.shift_remove("XDG_CURRENT_DESKTOP");
        let sc_xdg = FakeSystemctl::xdg();
        let runner_xdg = |p: &str, a: &[&str], o: &RunOptions| sc_xdg.run(p, a, o);
        let out = RefCell::new(Vec::<String>::new());
        let log = |line: &str| out.borrow_mut().push(line.to_owned());
        let find_none = |_env: &Env| Box::pin(async { None }) as BoxFuture<'_, Option<ServiceRuntime>>;
        let mut opts_nd = ServiceOptions::new(&no_desktop_env, home, Platform::Linux);
        opts_nd.run_cmd = &runner_xdg;
        opts_nd.log = &log;
        opts_nd.default_launcher = Some(launcher);
        opts_nd.node = NodeChoice::Omit;
        opts_nd.find = Some(&find_none);
        assert_eq!(service_main(&["install"], &opts_nd).await.unwrap(), 1);
        assert!(!f.home.join("config").exists());
        out.borrow_mut().clear();
        assert_eq!(service_main(&["status"], &opts_nd).await.unwrap(), 3);
        assert_eq!(*out.borrow(), vec!["No desktop session was found.", "Engine: not running"]);

        // Systemd status returns is-active exit code and prints runtime file validity.
        let mut sc_inactive = FakeSystemctl::systemd();
        sc_inactive.is_active_service = Err((3, "inactive\n"));
        let runner_in = |p: &str, a: &[&str], o: &RunOptions| sc_inactive.run(p, a, o);
        out.borrow_mut().clear();
        opts_nd.run_cmd = &runner_in;
        assert_eq!(service_main(&["status"], &opts_nd).await.unwrap(), 3);
        assert_eq!(*out.borrow(), vec!["inactive", "Runtime file: missing or invalid."]);

        // Unrelated unit file is kept and install fails without calling systemctl enable.
        let unit = unit_path(&f.env, home);
        fs::create_dir_all(Path::new(&unit).parent().unwrap()).unwrap();
        fs::write(&unit, "[Service]\nExecStart=/bin/true\n").unwrap();
        let sc_sys = FakeSystemctl::systemd();
        let runner_sys = |p: &str, a: &[&str], o: &RunOptions| sc_sys.run(p, a, o);
        let mut opts_sys = ServiceOptions::new(&f.env, home, Platform::Linux);
        opts_sys.run_cmd = &runner_sys;
        opts_sys.default_launcher = Some(launcher);
        opts_sys.node = NodeChoice::Omit;
        let err = service_main(&["install"], &opts_sys).await.unwrap_err();
        assert_eq!(err.to_string(), format!("ASB kept an unrelated service file: {unit}"));
        assert_eq!(sc_sys.args_list().len(), 2); // Only detect calls ran, no enable.

        // Symlinked autostart file is refused.
        let entry = autostart_path(&f.env, home);
        fs::create_dir_all(Path::new(&entry).parent().unwrap()).unwrap();
        let other = f.home.join("other");
        fs::write(&other, "keep").unwrap();
        std::os::unix::fs::symlink(&other, &entry).unwrap();
        let err = service_main(&["uninstall"], &opts_sys).await.unwrap_err();
        assert!(err.to_string().contains("unrelated service file") || err.to_string().contains("linked or non-file"));

        // Relative XDG_CONFIG_HOME or empty HOME refuses install/uninstall.
        let rel_env = env_with(&[("XDG_CONFIG_HOME", "relative/cfg")]);
        let opts_rel = ServiceOptions::new(&rel_env, "", Platform::Linux);
        assert_eq!(
            service_main(&["install"], &opts_rel).await.unwrap_err().to_string(),
            "XDG_CONFIG_HOME must be an absolute folder."
        );
    });
}

#[test]
fn real_child_process_edges_silent_signaled_large_output_and_timeout_leave_no_leaked_child() {
    use asb_core::process::run_command;
    use std::time::Duration;

    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let fake_sc = bin.join("systemctl");
    let pid_file = temp.path().join("child.pid");
    let mut env = env_with(&[
        ("HOME", temp.path().to_str().unwrap()),
        ("PATH", &format!("{}:/usr/bin:/bin", bin.display())),
        ("XDG_CURRENT_DESKTOP", "XFCE"),
    ]);

    let search_path = env.clone();
    let run_command = |program: &str, args: &[&str], options: &RunOptions| {
        assert!(options.env.is_none(), "1.26.0 gives no environment");
        run_command(program, args, &RunOptions { env: Some(&search_path), ..*options })
    };
    // 1. Silent exit 0 on show-environment + is-active -> falls back to xdg.
    fs::write(&fake_sc, "#!/bin/sh\nexit 0\n").unwrap();
    chmod(&fake_sc, 0o755);
    assert_eq!(autostart_mode(&env, &run_command), AutostartMode::Xdg);

    // 2. Signaled child (SIGTERM) is treated as failure and reaped.
    fs::write(&fake_sc, "#!/bin/sh\nkill -TERM $$\n").unwrap();
    chmod(&fake_sc, 0o755);
    assert_eq!(autostart_mode(&env, &run_command), AutostartMode::Xdg);

    // 3. Large output exceeding max_buffer is terminated cleanly.
    fs::write(&fake_sc, "#!/bin/sh\ndd if=/dev/zero bs=4096 count=600 2>/dev/null | tr '\\0' 'a'\n").unwrap();
    chmod(&fake_sc, 0o755);
    assert_eq!(autostart_mode(&env, &run_command), AutostartMode::Xdg);

    // 4. Hanging child with a bounded timeout is killed and leaves no live process behind.
    fs::write(&fake_sc, format!("#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n", pid_file.display())).unwrap();
    chmod(&fake_sc, 0o755);
    let timed_runner = |program: &str, args: &[&str], options: &RunOptions| -> Result<RunOutput, RunError> {
        let bounded = RunOptions { timeout: Some(Duration::from_millis(150)), ..*options };
        run_command(program, args, &bounded)
    };
    env.insert("XDG_CURRENT_DESKTOP".into(), "XFCE".into());
    assert_eq!(autostart_mode(&env, &timed_runner), AutostartMode::Xdg);
    if let Ok(pid_text) = fs::read_to_string(&pid_file)
        && let Ok(pid) = pid_text.trim().parse::<u32>()
    {
        assert!(!asb_core::process::pid_alive(pid), "timed-out child {pid} must not remain alive");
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
        let f = ModeFixture::new();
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
