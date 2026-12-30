//! A made-up machine for the updater: a clock, `/proc`, programs, and an engine. No program starts, and no process
//! gets a signal.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::time::Duration;

use asb::updater::{PROCESS_SCRIPT, UpdatePlan, UpdaterTools, run_update};
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOptions, RunOutput};
use asb_engine::update::InstallKind;
use serde_json::Value;
use tempfile::TempDir;

use super::*;

/// The engine that started the update. It is above the largest PID of Linux.
const ENGINE_PID: f64 = 5_000_077.0;

/// The command line of a process, as `/proc` or `Win32_Process` has it.
fn line_of(is_windows: bool, name: &str) -> &'static str {
    if is_windows {
        return match name {
            "board" => r#""<root>\bin\asb-board.exe" -"#,
            "tray" => r#""<root>\bin\asb-tray.exe""#,
            "engine" => r#""<root>\bin\asb.exe" engine run"#,
            // The `asb` of npm, which waits for the program.
            "npmEngine" => r#"node.exe "<root>\scripts\asb.mjs" engine run"#,
            "npmLauncher" => r#"node.exe "<root>\scripts\asb.mjs""#,
            "relay" => r"<root>\bin\asb.exe bridge-process relay",
            "opener" => r"<root>\bin\asb-tray.exe -Open ",
            "connector" => r#""<root>\bin\asb.exe" connector run"#,
            _ => panic!("{name}"),
        };
    }
    match name {
        "board" => "<root>/bin/asb-board\0-\0",
        "tray" => "<root>/bin/asb-tray\0",
        "newEngine" => "<new>/bin/asb\0service\0run\0",
        "connector" => "<root>/bin/asb\0connector\0run\0",
        "otherBoard" => "/other/bin/asb-board\0-\0",
        "otherEngine" => "/other/bin/asb\0engine\0run\0",
        _ => panic!("{name}"),
    }
}

struct Process {
    pid: i32,
    line: String,
    /// Milliseconds until its end after each request; `None`: it stays.
    term: Option<i64>,
    kill: Option<i64>,
    stop: Option<i64>,
    /// It starts with the new version.
    is_of_new: bool,
    gone_at: i64,
}

pub struct Played {
    /// The commands, signals, and starts.
    pub calls: Vec<String>,
    pub is_done: bool,
    pub state: String,
    /// The build of the install at the end.
    pub installed: String,
}

pub struct World<'a> {
    story: &'a Value,
    home: TempDir,
    pub root: String,
    pub directory: String,
    launcher: String,
    clock: AtomicI64,
    is_new: AtomicBool,
    answers_at: AtomicI64,
    processes: Mutex<Vec<Process>>,
    calls: Mutex<Vec<String>>,
}

fn millis(value: &Value) -> Option<i64> {
    value.as_i64()
}

impl<'a> World<'a> {
    pub fn new(story: &'a Value) -> Self {
        let home = tempfile::tempdir().unwrap();
        let at = |name: &str| text(home.path().join(name));
        let is_windows = story["platform"] == "win32";
        let root = at(match (story["kind"] == "npm", is_windows) {
            (true, true) => "npm/node_modules/agent-switch-board",
            (true, false) => "npm/lib/node_modules/agent-switch-board",
            _ => "share/asb/releases/2.0.0",
        });
        let directory = at("state/update");
        let new = format!("{}/9.9.9", root.rsplit_once('/').unwrap().0);
        let line = |name: &str| line_of(is_windows, name).replace("<root>", &root).replace("<new>", &new);
        let process = |item: &Value| Process {
            pid: item["pid"].as_i64().unwrap() as i32,
            line: line(item["name"].as_str().unwrap()),
            term: millis(&item["term"]),
            kill: millis(&item["kill"]),
            stop: millis(&item["stop"]),
            is_of_new: item["isOfNew"] == true,
            gone_at: i64::MAX,
        };
        let processes = story["processes"].as_array().unwrap().iter().map(process).collect::<Vec<_>>();
        let launcher = if story["launcher"] == true { at("bin/asb") } else { String::new() };
        fs::create_dir_all(at("proc/self")).unwrap();
        fs::create_dir_all(at("bin")).unwrap();
        if !launcher.is_empty() {
            write(&launcher, "old launcher");
        }
        let world = Self {
            story,
            root,
            directory,
            launcher,
            clock: AtomicI64::new(1_000),
            is_new: AtomicBool::default(),
            answers_at: AtomicI64::new(i64::MAX),
            processes: processes.into(),
            calls: Mutex::default(),
            home,
        };
        world.write_old();
        world.add_program(&format!("{}/{NEW}/package", world.directory));
        world.show_processes();
        world
    }

    fn at(&self, name: &str) -> String {
        text(self.home.path().join(name))
    }

    fn is_windows(&self) -> bool {
        self.story["platform"] == "win32"
    }

    fn add_program(&self, folder: &str) {
        write(format!("{folder}/bin/{}", if self.is_windows() { "asb.exe" } else { "asb" }), "made-up program");
    }

    fn write_old(&self) {
        write(format!("{}/src/build.txt", self.root), OLD);
        write(format!("{}/README.md", self.root), "old");
        let _ = fs::remove_dir_all(format!("{}/bin", self.root));
        if self.story["programs"] == true {
            self.add_program(&self.root);
        }
    }

    fn install(&self, is_old: bool) {
        if is_old {
            self.is_new.store(false, Relaxed);
            self.write_old();
            if !self.launcher.is_empty() {
                write(&self.launcher, "old launcher");
            }
            return;
        }
        self.is_new.store(true, Relaxed);
        write(format!("{}/src/build.txt", self.root), NEW);
        self.add_program(&self.root);
    }

    /// The text with `/` and placeholders.
    fn plain(&self, text: &str) -> String {
        let text = text.replace('\\', "/").replace(&self.root, "<root>").replace(&self.directory, "<update>");
        text.replace(self.home.path().to_str().unwrap(), "<home>")
    }

    fn is_alive(&self, process: &Process) -> bool {
        self.clock.load(Relaxed) < process.gone_at && (!process.is_of_new || self.is_new.load(Relaxed))
    }

    fn show_processes(&self) {
        if self.is_windows() {
            return;
        }
        for process in self.processes.lock().unwrap().iter() {
            let folder = self.at(&format!("proc/{}", process.pid));
            if !self.is_alive(process) {
                let _ = fs::remove_dir_all(folder);
            } else {
                write(format!("{folder}/cmdline"), &process.line);
            }
        }
    }

    fn pass(&self, ms: i64) {
        self.clock.store(self.clock.load(Relaxed) + ms, Relaxed);
        self.show_processes();
    }

    fn end(&self, pid: i32, is_forced: bool) {
        for process in self.processes.lock().unwrap().iter_mut().filter(|process| process.pid == pid) {
            if let Some(wait) = if is_forced { process.kill } else { process.term } {
                process.gone_at = process.gone_at.min(self.clock.load(Relaxed) + wait);
            }
        }
        self.show_processes();
    }

    fn stop_engine(&self) {
        self.answers_at.store(i64::MAX, Relaxed);
        for process in self.processes.lock().unwrap().iter_mut() {
            if let Some(wait) = process.stop.filter(|_| !process.is_of_new) {
                process.gone_at = process.gone_at.min(self.clock.load(Relaxed) + wait);
            }
        }
        self.show_processes();
    }

    fn start_engine(&self) {
        let wait = millis(&self.story["starts"][if self.is_new.load(Relaxed) { "new" } else { "old" }]);
        if let Some(wait) = wait.filter(|_| self.answers_at.load(Relaxed) == i64::MAX) {
            self.answers_at.store(self.clock.load(Relaxed) + wait, Relaxed);
        }
    }

    fn step_of(line: &str) -> &'static str {
        let is_old = |old: &str| line.contains(old);
        match line {
            _ if line.contains("MainPID") => "show",
            _ if line.ends_with("/scripts/asb --package install") => {
                ["install-new", "install-old"][usize::from(is_old("/previous/"))]
            }
            _ if line.contains(" pack ") => ["pack-new", "pack-old"][usize::from(is_old("/previous "))],
            _ if line.contains(" install -g ") => ["install-new", "install-old"][usize::from(is_old("/old/"))],
            _ if line.contains(" stop asb.service") => "service-stop",
            _ if line.contains("reset-failed") => "reset-failed",
            _ if line.contains("restart") => "restart",
            _ if line.starts_with("taskkill") => "taskkill",
            _ if line.ends_with(" engine stop") => "stop",
            _ if line.ends_with(" engine start") => "start",
            _ if line.ends_with(" engine install") => "engine-install",
            _ => panic!("{line}"),
        }
    }

    fn run(&self, program: &str, args: &[&str], options: &RunOptions) -> Result<RunOutput, RunError> {
        let line = self.plain(&[&[program], args].concat().join(" "));
        let home = text(self.home.path());
        assert_eq!((options.cwd, options.windows_hide, options.max_buffer), (Some(&*home), true, 16 * 1024 * 1024));
        let env = options.env.unwrap();
        let vars = ["ASB_UPDATE_ROOT", "XDG_DATA_HOME"];
        let vars = vars.into_iter().filter_map(|name| Some(format!("{name}={}", self.plain(env.get(name)?))));
        let is_script = args.contains(&PROCESS_SCRIPT);
        let step = if is_script { "processes" } else { Self::step_of(&line) };
        let start = if is_script { "processes".to_owned() } else { line };
        let parts: Vec<_> =
            [start].into_iter().chain(vars).chain([options.timeout.unwrap().as_millis().to_string()]).collect();
        self.calls.lock().unwrap().push(parts.join(" | "));

        let value = &self.story["steps"][step];
        let field = |name: &str| value[name].as_str().unwrap_or_default().to_owned();
        self.pass(value["ms"].as_i64().unwrap_or(0));
        let error = || RunError {
            message: format!("Command failed: {step}\nraw text"),
            stdout: field("out"),
            stderr: field("err"),
            ..RunError::default()
        };
        if step == "pack-old" {
            // The copy of the old ASB is there before the install.
            assert_eq!(fs::read_to_string(format!("{}/src/build.txt", args[2])).unwrap(), OLD);
        }
        if value["fail"] == "before" {
            return Err(error());
        }
        let mut stdout = field("out");
        match step {
            "show" => stdout = self.story["mainPid"].as_str().unwrap().to_owned(),
            "processes" => {
                let processes = self.processes.lock().unwrap();
                let alive = processes.iter().filter(|process| self.is_alive(process));
                stdout = alive.map(|process| format!("{} {}\r\n", process.pid, process.line)).collect();
            }
            "taskkill" => self.end(args.last().unwrap().parse().unwrap(), args.contains(&"/F")),
            "pack-new" | "pack-old" => {
                write(format!("{}/agent-switch-board-1.0.0.tgz", args.last().unwrap()), "");
            }
            "install-new" | "install-old" => self.install(step == "install-old"),
            "stop" | "service-stop" => self.stop_engine(),
            "restart" => {
                self.stop_engine();
                self.start_engine();
            }
            "start" | "engine-install" => self.start_engine(),
            _ => {}
        }
        if value["fail"] == "after" { Err(error()) } else { Ok(RunOutput { stdout, stderr: field("err") }) }
    }

    pub fn play(&self) -> Played {
        let is_windows = self.is_windows();
        let npm = if self.story["npm"] == true { "C:/node/node_modules/npm/bin/npm-cli.js" } else { "" };
        let plan = UpdatePlan {
            kind: if self.story["kind"] == "npm" { InstallKind::Npm } else { InstallKind::User },
            root: self.root.clone(),
            launcher: self.launcher.clone(),
            directory: self.directory.clone(),
            build: NEW.into(),
            from: OLD.into(),
            pid: ENGINE_PID,
        };
        let env: Env = [("PATH".to_owned(), self.at("bin"))].into();
        let (home, proc_root) = (text(self.home.path()), self.at("proc"));
        let runner = |program: &str, args: &[&str], options: &RunOptions| self.run(program, args, options);
        let is_done = run_update(
            &plan,
            UpdaterTools {
                platform: if is_windows { Platform::Windows } else { Platform::Linux },
                env: &env,
                home: &home,
                system: "linux-x64",
                node: is_windows.then_some("C:\\node\\node.exe"),
                run: &runner,
                start: &|program, args| {
                    let line = [&["open", program], args].concat().join(" ");
                    self.calls.lock().unwrap().push(self.plain(&line));
                    Ok(())
                },
                kill: &|pid, is_forced| {
                    let signal = if is_forced { "SIGKILL" } else { "SIGTERM" };
                    self.calls.lock().unwrap().push(format!("kill {pid} {signal}"));
                    self.end(pid, is_forced);
                },
                engine_build: &|| {
                    // This engine needs no start command.
                    let is_alone = self.story["startsAlone"] == true
                        && (self.is_new.load(Relaxed) == (self.story["starts"]["old"] == Value::Null));
                    let answers = is_alone || self.clock.load(Relaxed) >= self.answers_at.load(Relaxed);
                    answers.then(|| if self.is_new.load(Relaxed) { NEW } else { OLD }.to_owned())
                },
                exists: &|file| self.plain(file) == npm,
                now: &|| self.clock.load(Relaxed),
                sleep: &|time| self.pass(Duration::as_millis(&time) as i64),
                proc_root: &proc_root,
                log: &|_| {},
            },
        );
        assert!(!Path::new(&format!("{}/{NEW}", self.directory)).exists());
        Played {
            is_done: is_done.unwrap(),
            state: fs::read_to_string(format!("{}/state.json", self.directory)).unwrap(),
            installed: fs::read_to_string(format!("{}/src/build.txt", self.root)).unwrap(),
            calls: std::mem::take(&mut *self.calls.lock().unwrap()),
        }
    }
}
