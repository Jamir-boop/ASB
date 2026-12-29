//! The parts of `test/asb-service.test.mjs`, `test/asb-windows.test.mjs`, and `test/platform-paths.test.mjs` about `asb engine` that need no
//! engine process. `process/` has the tests with a real one.

use std::cell::RefCell;
use std::future::Future;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

use asb::engine::{
    self, Detached, EngineTools, engine_folders, engine_log_path, read_asb_build, switchboard_port, tray_launcher,
};
use asb::engine_windows::{self, RUN_KEY, START_MENU_LINK_SCRIPT, WindowsTools, tray_command, writes_engine_log};
use asb::instance::ServiceRuntime;
use asb::service::{BoxFuture, should_start_tray};
use asb_core::platform::{Env, Platform};
use asb_core::positions::reader_positions_path;
use asb_core::process::{RunError, RunOptions, RunOutput};

fn run_paused<T>(future: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(future))
}

fn env_of(values: &[(&str, &str)]) -> Env {
    values.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

fn output(stdout: &str) -> RunOutput {
    RunOutput { stdout: stdout.into(), stderr: String::new() }
}

#[test]
fn the_engine_helpers_choose_the_tray_the_tray_launcher_and_the_log_path() {
    let bus = ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1/bus");
    assert!(should_start_tray(&env_of(&[bus]), Platform::Linux));
    assert!(!should_start_tray(&env_of(&[bus, ("ASB_TRAY", "0")]), Platform::Linux));
    assert!(!should_start_tray(&Env::new(), Platform::Linux));
    assert!(!should_start_tray(&env_of(&[bus]), Platform::Windows));
    let launcher = |values: &[(&str, &str)]| tray_launcher(&env_of(values), "/opt/package");
    assert_eq!(launcher(&[("ASB_INSTALLED_LAUNCHER", "/opt/asb/bin/asb")]), "/opt/asb/bin/asb");
    for values in [&[][..], &[("ASB_INSTALLED_LAUNCHER", "bin/asb")]] {
        assert_eq!(launcher(values), "/opt/package/scripts/asb");
    }
    if cfg!(unix) {
        let log = |env| engine_log_path(&env, Platform::Linux, "/home/a");
        assert_eq!(log(env_of(&[("XDG_STATE_HOME", "/state")])), "/state/asb/engine.log");
        assert_eq!(log(Env::new()), "/home/a/.local/state/asb/engine.log");
    }
}

#[test]
fn only_a_whole_port_number_starts_an_engine() {
    let port = |value: &str| switchboard_port(&env_of(&[("PORT", value)])).map_err(|error| error.to_string());
    assert_eq!(switchboard_port(&Env::new()).unwrap(), 4629);
    for (value, number) in
        [("1", 1), ("65535", 65535), (" 48000 ", 48000), ("0x1000", 4096), ("1e3", 1000), ("80.0", 80)]
    {
        assert_eq!(port(value), Ok(number), "{value:?}");
    }
    for value in ["", "0", "65536", "-1", "80.5", "x", "NaN", "Infinity", " ", "1 2"] {
        assert_eq!(port(value), Err("PORT must be an integer from 1 to 65535.".into()), "{value:?}");
    }
}

/// `readAsbBuild` (`test/asb-service.test.mjs:1406`)
#[test]
fn the_build_file_gives_the_commit_and_its_time_and_any_other_text_gives_no_build() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("build.txt").to_str().unwrap().to_owned();
    let empty = (String::new(), 0);
    assert_eq!(read_asb_build(&file), empty);
    let commit = "a".repeat(40);
    for text in [
        "".into(),
        "dev\n".into(),
        // The text of a checkout, which no export filled.
        "$Format:%H %ct$\n".into(),
        format!("{} 1762344344\n", "A".repeat(40)),
        format!("{} 1762344344\n", "a".repeat(39)),
        commit.clone(),
        format!("{commit}  1762344344\n"),
        format!("{commit} 1762344344\n\n"),
        format!("{commit} 1762344344 \n"),
        format!(" {commit} 1762344344\n"),
        format!("{commit} -1\n"),
        format!("{commit} 1234567890123\n"),
        format!("{commit} \n"),
    ] {
        std::fs::write(&file, &text).unwrap();
        assert_eq!(read_asb_build(&file), empty, "{text:?}");
    }
    for text in [format!("{commit} 1762344344\n"), format!("{commit} 1762344344")] {
        std::fs::write(&file, text).unwrap();
        assert_eq!(read_asb_build(&file), (commit.clone(), 1_762_344_344_000));
    }
    std::fs::write(&file, format!("{commit} 999999999999\n")).unwrap();
    assert_eq!(read_asb_build(&file).1, 999_999_999_999_000);
    assert_eq!(read_asb_build(folder.path().to_str().unwrap()), empty);
}

fn runtime() -> ServiceRuntime {
    ServiceRuntime { pid: 12, port: 23456, source_token: "a".repeat(64) }
}

/// The start on Linux.
#[cfg(unix)]
mod user_service {
    use std::cell::Cell;
    use std::os::unix::fs::PermissionsExt as _;

    use asb::engine::start_engine;

    use super::*;

    /// The answers of a made-up `systemctl`, and the search in which the engine answers.
    #[derive(Clone, Copy, Default)]
    struct Fake {
        enabled: bool,
        start_fails: bool,
        condition_fails: bool,
        show_fails: bool,
        answer_at: Option<usize>,
    }

    struct Started {
        result: Result<ServiceRuntime, String>,
        calls: Vec<String>,
        warnings: Vec<String>,
    }

    fn start_with_fake(fake: Fake, env: &Env) -> Started {
        let (calls, warnings, finds) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()), Cell::new(0));
        let systemctl = |args: &'static [&'static str]| -> BoxFuture<'_, Result<RunOutput, RunError>> {
            calls.borrow_mut().push(format!("systemctl {}", args.join(" ")));
            let fails =
                |is_failed: bool, text: &str| if is_failed { Err(RunError::default()) } else { Ok(output(text)) };
            let reply = match args[1] {
                "is-enabled" => fails(!fake.enabled, "enabled\n"),
                "show" => fails(fake.show_fails, if fake.condition_fails { "no\n" } else { "yes\n" }),
                _ => fails(fake.start_fails, ""),
            };
            Box::pin(async { reply })
        };
        let find = || -> BoxFuture<'_, _> {
            let is_there = fake.answer_at == Some(finds.replace(finds.get() + 1));
            Box::pin(async move { is_there.then(runtime) })
        };
        let start_program = |start: Detached<'_>| {
            calls.borrow_mut().push(format!("start {} {}", start.program, start.args.join(" ")));
            // The detached engine gets the glibc settings of the engine, but the user value stays.
            let settings = [("MALLOC_MMAP_THRESHOLD_", "131072"), ("MALLOC_TRIM_THRESHOLD_", "131072")];
            let expected: Env = env_of(&settings).into_iter().chain(env.clone()).collect();
            assert_eq!(*start.env, expected);
            assert_eq!(start.log.unwrap().metadata().unwrap().len(), 0);
            Err(io::ErrorKind::NotFound.into())
        };
        let log = |line: &str| warnings.borrow_mut().push(line.to_owned());
        let tools = EngineTools {
            systemctl: &systemctl,
            start_program: &start_program,
            log_error: &log,
            ..EngineTools::new(env, "/nonexistent", "/opt/asb/bin/asb", &find)
        };
        let result = run_paused(start_engine(&tools)).map_err(|error| error.to_string());
        Started { result, calls: calls.take(), warnings: warnings.take() }
    }

    #[test]
    fn engine_start_uses_the_enabled_user_service_a_detached_engine_or_the_running_engine() {
        const JOURNAL: &str = "ASB cannot start its engine. See journalctl --user -u asb.service.";
        const DETACHED: &str = "start /opt/asb/bin/asb engine run";
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join("state").to_str().unwrap().to_owned();
        let env = env_of(&[("XDG_STATE_HOME", &state), ("MALLOC_ARENA_MAX", "8")]);
        let log = format!("{state}/asb/engine.log");
        let no_engine = format!("ASB cannot start its engine. See {log}.");
        let service = [
            "systemctl --user is-enabled asb.service",
            "systemctl --user start asb.service",
            "systemctl --user show --property=ConditionResult --value asb.service",
        ];
        let start = |fake| start_with_fake(fake, &env);
        let enabled = Fake { enabled: true, answer_at: Some(3), ..Fake::default() };

        let skipped = Fake { condition_fails: true, ..enabled };
        let started = start(skipped);
        assert_eq!(
            (started.result, started.calls),
            (Ok(runtime()), [&service[..], &[DETACHED]].concat().iter().map(|call| (*call).to_owned()).collect())
        );
        let warning = "The ASB user service starts a launcher that is gone, so ASB starts its engine without it. Run asb service install to repair the service.";
        assert_eq!(started.warnings, [warning]);
        let started = start(Fake { answer_at: None, ..skipped });
        assert_eq!((started.result, started.warnings.len()), (Err(no_engine.clone()), 1));

        for show_fails in [false, true] {
            let started = start(Fake { show_fails, ..enabled });
            assert_eq!((started.result, started.warnings.len()), (Ok(runtime()), 0));
            assert_eq!(started.calls, service);
            assert_eq!(start(Fake { show_fails, answer_at: None, ..enabled }).result, Err(JOURNAL.into()));
        }

        let detached = Fake { answer_at: Some(3), ..Fake::default() };
        let started = start(detached);
        assert_eq!((started.result, started.calls), (Ok(runtime()), vec![service[0].to_owned(), DETACHED.to_owned()]));
        let mode = |file: &str| std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&log), mode(&format!("{state}/asb"))), (0o600, 0o700));
        std::fs::write(&log, "old output").unwrap();
        assert_eq!(start(Fake::default()).result, Err(no_engine));
        // The previous log stays as engine.log.1.
        assert_eq!(std::fs::read_to_string(format!("{log}.1")).unwrap(), "old output");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "");

        assert_eq!(start(Fake { start_fails: true, ..enabled }).result, Err(JOURNAL.into()));
        let running = start(Fake { answer_at: Some(0), ..Fake::default() });
        assert_eq!((running.result, running.calls.len()), (Ok(runtime()), 0));
    }

    /// No baseline test: 200 ms between two searches, and 10 s in all.
    #[test]
    fn the_start_searches_every_200_ms_for_10_s() {
        let home = tempfile::tempdir().unwrap();
        let env = env_of(&[("XDG_STATE_HOME", home.path().to_str().unwrap())]);
        let (finds, lasted) = run_paused(async {
            let (start, finds) = (tokio::time::Instant::now(), Cell::new(0));
            let find = || -> BoxFuture<'_, _> {
                finds.set(finds.get() + 1);
                Box::pin(async { None })
            };
            let systemctl =
                |_: &'static [&'static str]| -> BoxFuture<'_, _> { Box::pin(async { Err(RunError::default()) }) };
            let tools = EngineTools {
                systemctl: &systemctl,
                start_program: &|_| Ok(()),
                ..EngineTools::new(&env, "/nonexistent", "/opt/asb/bin/asb", &find)
            };
            start_engine(&tools).await.unwrap_err();
            (finds.get(), start.elapsed())
        });
        assert_eq!((finds, lasted), (51, Duration::from_secs(10)));
    }
}

/// `the Windows engine limits its cache folder too, which holds the reader positions`. `asb-engine` has the test of the key.
#[test]
fn the_windows_engine_limits_its_cache_folder_too() {
    let env = env_of(&[("APPDATA", "D:\\Roaming"), ("LOCALAPPDATA", "D:\\Local")]);
    let expected = ["D:\\Roaming\\asb", "D:\\Local\\asb\\state", "D:\\Local\\asb\\run", "D:\\Local\\asb\\cache"];
    assert_eq!(engine_folders(&env, Platform::Windows, "C:\\Users\\a"), expected);
    let file = reader_positions_path(&env, Platform::Windows, "C:\\Users\\a");
    assert_eq!(file, "D:\\Local\\asb\\cache\\readers\\positions.json");
    let file = reader_positions_path(&env_of(&[("XDG_CACHE_HOME", "/cache")]), Platform::Linux, "/home/a");
    assert_eq!(file, "/cache/asb/readers/positions.json");
}

#[test]
fn the_windows_engine_writes_its_log_with_no_console_or_when_the_tray_sets_asb_engine_log() {
    assert!(writes_engine_log(&Env::new(), false));
    assert!(!writes_engine_log(&Env::new(), true));
    assert!(writes_engine_log(&env_of(&[("ASB_ENGINE_LOG", "1")]), true));
    assert!(!writes_engine_log(&env_of(&[("ASB_ENGINE_LOG", "0")]), true));
}

/// `the Run value starts the hidden tray script with the node.exe that runs ASB`: 2.0.0 has a tray program.
#[test]
fn the_run_value_starts_the_tray_program() {
    assert_eq!(RUN_KEY, "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let root = "C:\\Users\\a b\\AppData\\Roaming\\npm\\node_modules\\agent-switch-board";
    assert_eq!(tray_command(root), format!("\"{root}\\bin\\asb-tray.exe\""));
}

/// The words, the environment, `windowsHide`, and the time limit of a program that ran.
type Exec = (Vec<String>, Option<Env>, bool, Option<Duration>);

/// `engineFakes`
struct WindowsWorld {
    env: Env,
    /// The answers of each search; the last one stays.
    running: RefCell<Vec<Option<ServiceRuntime>>>,
    query_fails: bool,
    tray_fails: bool,
    link: Result<&'static str, RunError>,
    exec: Mutex<Vec<Exec>>,
    starts: RefCell<Vec<(String, Vec<String>, Env)>>,
    logs: RefCell<Vec<String>>,
}

fn engine_of(pid: u32) -> Option<ServiceRuntime> {
    Some(ServiceRuntime { pid, port: 4629, source_token: "a".repeat(64) })
}

impl WindowsWorld {
    fn new(running: &[Option<ServiceRuntime>]) -> Self {
        Self {
            env: env_of(&[("LOCALAPPDATA", "C:\\Users\\a\\AppData\\Local")]),
            running: running.to_vec().into(),
            query_fails: false,
            tray_fails: false,
            link: Ok(""),
            exec: Mutex::default(),
            starts: RefCell::default(),
            logs: RefCell::default(),
        }
    }

    fn started() -> Self {
        Self::new(&[None, engine_of(41)])
    }

    fn run(&self, command: &str) -> Result<i32, String> {
        let find = || -> BoxFuture<'_, _> {
            let mut running = self.running.borrow_mut();
            let next = if running.len() > 1 { running.remove(0) } else { running[0].clone() };
            Box::pin(async { next })
        };
        let start_program = |start: Detached<'_>| {
            assert!(start.log.is_none());
            let args = start.args.iter().map(|arg| (*arg).to_owned()).collect();
            self.starts.borrow_mut().push((start.program.into(), args, start.env.clone()));
            if self.tray_fails { Err(io::ErrorKind::NotFound.into()) } else { Ok(()) }
        };
        // The runner is `Sync`.
        let Self { exec, link, query_fails, .. } = self;
        let run = |program: &str, args: &[&str], options: &RunOptions| {
            let words = [program].iter().chain(args).map(|word| (*word).to_owned()).collect();
            let call = (words, options.env.cloned(), options.windows_hide, options.timeout);
            exec.lock().unwrap().push(call);
            match program {
                "powershell.exe" => link.clone().map(output),
                _ if *query_fails && args[0] == "query" => Err(RunError::default()),
                _ => Ok(output("")),
            }
        };
        let log = |line: &str| self.logs.borrow_mut().push(line.to_owned());
        let log_error = |line: &str| self.logs.borrow_mut().push(format!("error: {line}"));
        let engine = EngineTools {
            start_program: &start_program,
            log: &log,
            log_error: &log_error,
            start_limit: engine_windows::START_LIMIT,
            ..EngineTools::new(&self.env, "C:\\Users\\a", "C:\\asb\\bin\\asb.exe", &find)
        };
        let tools = WindowsTools { engine, run: &run, root: "C:\\asb" };
        let engine_run = Box::pin(async { unreachable!("no engine runs here") });
        run_paused(engine_windows::main(&[command], &tools, engine_run)).map_err(|error| error.to_string())
    }

    /// The programs that ran, with their arguments.
    fn programs(&self) -> Vec<Vec<String>> {
        self.exec.lock().unwrap().iter().map(|(words, ..)| words.clone()).collect()
    }
}

#[test]
fn asb_engine_install_on_windows_writes_the_run_value_then_the_start_menu_link_then_starts_the_tray_and_waits_for_the_engine()
 {
    let world = WindowsWorld::started();
    assert_eq!(world.run("install"), Ok(0));
    let run_value = "\"C:\\asb\\bin\\asb-tray.exe\"";
    let link = ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", START_MENU_LINK_SCRIPT];
    assert_eq!(
        world.programs(),
        [&["reg", "add", RUN_KEY, "/v", "ASB", "/t", "REG_SZ", "/d", run_value, "/f"][..], &link[..]]
    );
    {
        // The link script gets the program, `-Open`, the folder, the icon, and the app ID only in the environment, never in its text.
        let exec = world.exec.lock().unwrap();
        assert_eq!((&exec[0].1, exec[0].2, exec[0].3), (&None, true, None));
        let mut env = world.env.clone();
        env.extend(env_of(&[
            ("ASB_LINK_MODE", "write"),
            ("ASB_LINK_TARGET", "C:\\asb\\bin\\asb-tray.exe"),
            ("ASB_LINK_ARGS", "-Open"),
            ("ASB_LINK_ROOT", "C:\\asb"),
            ("ASB_LINK_ICON", "C:\\asb\\assets\\icons\\asb.ico"),
            ("ASB_LINK_APP_ID", "local.asb.AgentSwitchBoard"),
        ]));
        assert_eq!((exec[1].1.as_ref(), exec[1].2, exec[1].3), (Some(&env), true, Some(Duration::from_secs(30))));
    }
    // The tray starts with no PowerShell between them.
    assert_eq!(*world.starts.borrow(), [("C:\\asb\\bin\\asb-tray.exe".to_owned(), vec![], world.env.clone())]);
    let logs = [
        "ASB starts when you sign in to Windows.",
        "ASB is in the Start menu.",
        "ASB engine: running. PID 41, port 4629.",
    ];
    assert_eq!(*world.logs.borrow(), logs);
    let failed = WindowsWorld { tray_fails: true, ..WindowsWorld::started() };
    assert_eq!(failed.run("start"), Err("ASB cannot start its tray.".into()));
    assert!(failed.logs.borrow().is_empty());
}

#[test]
fn the_start_menu_link_script_has_no_path_and_touches_only_a_link_of_asb() {
    let script = START_MENU_LINK_SCRIPT;
    for text in ["C:\\", "asb-tray", "node.exe", "-Open", "local.asb.AgentSwitchBoard"] {
        assert!(!script.contains(text), "{text}");
    }
    for part in [
        "$mark = 'Agent Switch Board (generated by ASB)'",
        "[Environment]::GetFolderPath('Programs')",
        "WindowStyle = 7",
        "$link.Description = $mark",
        "$env:ASB_LINK_TARGET",
        "$env:ASB_LINK_ARGS",
        "$env:ASB_LINK_ROOT",
        "$env:ASB_LINK_ICON",
        "[AsbLinkId]::Set($file, $env:ASB_LINK_APP_ID)",
        "SHGetPropertyStoreFromParsingName",
        "9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3",
        "pid = 5",
        "vt = 31",
        "store.Commit()",
    ] {
        assert!(script.contains(part), "{part}");
    }
    let place = |text| script.find(text).unwrap();
    assert!(place("Add-Type") > place("$link.Save()"));
    assert!(place("if ($env:ASB_LINK_MODE -eq 'remove')") < place("Add-Type"));
    // A link without the mark ends the script before each write.
    assert!(place("$link.Description -ne $mark") < place("Remove-Item"));
}

#[test]
fn a_failed_start_menu_link_script_logs_its_reason_and_install_still_returns_0_and_starts_the_engine() {
    let error = |message: &str, stderr: &str| {
        Err(RunError { message: message.into(), stderr: stderr.into(), ..RunError::default() })
    };
    let denied = "Access is denied.\r\nAt line:9 char:1\r\n";
    let failed = WindowsWorld { link: error("Command failed: powershell.exe", denied), ..WindowsWorld::started() };
    assert_eq!(failed.run("install"), Ok(0));
    assert_eq!(
        *failed.logs.borrow(),
        [
            "ASB starts when you sign in to Windows.",
            "ASB cannot write its Start menu link: Access is denied.",
            "ASB engine: running. PID 41, port 4629.",
        ]
    );
    assert_eq!(failed.starts.borrow().len(), 1);
    // Without a PowerShell message (for example, no powershell.exe), the error message is the reason.
    let missing = WindowsWorld { link: error("spawn powershell.exe ENOENT", ""), ..WindowsWorld::started() };
    assert_eq!(missing.run("install"), Ok(0));
    assert_eq!(missing.logs.borrow()[1], "ASB cannot write its Start menu link: spawn powershell.exe ENOENT");
}

#[test]
fn an_asb_lnk_that_asb_did_not_make_stays_and_the_script_prints_its_path_for_the_message() {
    const KEPT: &str = "ASB kept C:\\Programs\\ASB.lnk: it was not made by ASB.";
    let link = Ok("C:\\Programs\\ASB.lnk\r\n");
    let kept = WindowsWorld { link: link.clone(), ..WindowsWorld::started() };
    assert_eq!(kept.run("install"), Ok(0));
    let running = "ASB engine: running. PID 41, port 4629.";
    assert_eq!(*kept.logs.borrow(), ["ASB starts when you sign in to Windows.", KEPT, running]);
    let uninstall = WindowsWorld { link, ..WindowsWorld::new(&[None]) };
    assert_eq!(uninstall.run("uninstall"), Ok(0));
    let logs = [KEPT, "ASB no longer starts when you sign in to Windows.", "ASB engine is not running."];
    assert_eq!(*uninstall.logs.borrow(), logs);
}

#[test]
fn asb_engine_start_on_windows_starts_no_second_tray_when_an_engine_answers_and_status_names_the_tray_mode() {
    let running = WindowsWorld::new(&[engine_of(7)]);
    assert_eq!(running.run("start"), Ok(0));
    assert!(running.programs().is_empty() && running.starts.borrow().is_empty());
    assert_eq!(running.run("status"), Ok(0));
    let logs = ["ASB engine: running. PID 7, port 4629.", "ASB engine: running. PID 7, port 4629, tray."];
    assert_eq!(*running.logs.borrow(), logs);
    let stopped = WindowsWorld::new(&[None]);
    assert_eq!((stopped.run("status"), stopped.run("stop")), (Ok(1), Ok(0)));
    assert_eq!(*stopped.logs.borrow(), ["ASB engine: not running.", "ASB engine is not running."]);
    let log = engine_log_path(&stopped.env, Platform::Windows, "C:\\Users\\a");
    assert_eq!(stopped.run("start"), Err(format!("ASB cannot start its engine. See {log}.")));
    assert_eq!(stopped.starts.borrow().len(), 1);
    assert_eq!(stopped.run("enable"), Ok(2));
    let usage = "error: Usage: asb engine run|start|stop|status|install|uninstall";
    assert_eq!(stopped.logs.borrow().last().unwrap(), usage);
}

#[test]
fn asb_engine_uninstall_on_windows_removes_the_start_menu_link_and_the_run_value_only_when_they_exist_then_stops_the_engine()
 {
    let query = ["reg", "query", RUN_KEY, "/v", "ASB"];
    let delete = ["reg", "delete", RUN_KEY, "/v", "ASB", "/f"];
    let done = ["ASB no longer starts when you sign in to Windows.", "ASB engine is not running."];
    let present = WindowsWorld::new(&[None]);
    assert_eq!(present.run("uninstall"), Ok(0));
    // The link script decides by the marker; it runs first, in remove mode, with the same script text.
    let programs = present.programs();
    assert_eq!(programs[0], ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", START_MENU_LINK_SCRIPT]);
    assert_eq!(present.exec.lock().unwrap()[0].1.as_ref().unwrap()["ASB_LINK_MODE"], "remove");
    assert_eq!(programs[1..], [&query[..], &delete[..]]);
    assert_eq!(*present.logs.borrow(), done);
    let missing = WindowsWorld { query_fails: true, ..WindowsWorld::new(&[None]) };
    assert_eq!(missing.run("uninstall"), Ok(0));
    assert_eq!(missing.programs()[1..], [&query[..]]);
    // A failed link removal logs its reason and does not stop the rest of the uninstall.
    let error =
        RunError { message: "Command failed".into(), stderr: "Access is denied.\r\n".into(), ..RunError::default() };
    let failed = WindowsWorld { link: Err(error), ..WindowsWorld::new(&[None]) };
    assert_eq!(failed.run("uninstall"), Ok(0));
    assert_eq!(failed.programs().len(), 3);
    assert_eq!(*failed.logs.borrow(), ["ASB cannot remove its Start menu link: Access is denied.", done[0], done[1]]);
}

/// The Linux command with a made-up engine search (`engine status and stop work through the shell launcher` has the real one).
#[test]
fn asb_engine_names_the_mode_of_the_running_engine_and_refuses_other_words() {
    for (main_pid, mode) in [(Some("12\n"), "user service"), (Some("0\n"), "detached"), (None, "detached")] {
        let env = Env::new();
        let (logs, errors) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let find = || -> BoxFuture<'_, _> { Box::pin(async { Some(runtime()) }) };
        let systemctl = |args: &'static [&'static str]| -> BoxFuture<'_, _> {
            assert_eq!(args, ["--user", "show", "-p", "MainPID", "--value", "asb.service"]);
            Box::pin(async move { main_pid.map(output).ok_or_else(RunError::default) })
        };
        let (log, log_error) = (
            |line: &str| logs.borrow_mut().push(line.to_owned()),
            |line: &str| errors.borrow_mut().push(line.to_owned()),
        );
        let tools = EngineTools {
            systemctl: &systemctl,
            log: &log,
            log_error: &log_error,
            ..EngineTools::new(&env, "/home/a", "/opt/asb/bin/asb", &find)
        };
        let main = |args: &'static [&'static str]| run_paused(engine::main(args, &tools, Box::pin(async { Ok(()) })));
        assert_eq!(main(&["status"]).unwrap(), 0);
        assert_eq!(*logs.borrow(), [format!("ASB engine: running. PID 12, port 23456, {mode}.")]);
        for args in [&[][..], &["restart"], &["install"], &["run", "--extra"]] {
            assert_eq!(main(args).unwrap(), 2);
        }
        assert_eq!(*errors.borrow(), ["Usage: asb engine run|start|stop|status"; 4]);
    }
}
