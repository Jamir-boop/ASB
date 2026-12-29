//! A made-up machine for the updater: a clock, `/proc`, programs, and an engine, as in `fixtures/make-package-update.mjs`. No program starts, and no process
//! gets a signal.

use std::io;
use std::os::unix::fs::symlink;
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
const OLD_TRAY: &str = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"<root>/scripts/asb-tray.ps1\" \"C:/node/node.exe\" -Open";

/// Which names the old install and its processes have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Names {
    Of1x,
    Of2x,
}

struct Process {
    pid: i32,
    line: String,
    /// The same with the names of 1.26.0.
    old_line: String,
    /// Milliseconds until its end after each request; `None`: it stays.
    term: Option<i64>,
    kill: Option<i64>,
    stop: Option<i64>,
    /// It starts with the new version.
    is_of_new: bool,
    gone_at: i64,
}

pub struct Played {
    /// The commands, signals, and starts, with the names of 1.26.0.
    pub calls: Vec<String>,
    pub lines: Vec<String>,
    pub is_done: bool,
    pub state: String,
    /// The build of the install at the end.
    pub installed: String,
    pub clock: i64,
}

pub struct World<'a> {
    story: &'a Value,
    names: Names,
    home: TempDir,
    pub root: String,
    pub directory: String,
    launcher: String,
    clock: AtomicI64,
    is_new: AtomicBool,
    answers_at: AtomicI64,
    processes: Mutex<Vec<Process>>,
    calls: Mutex<Vec<String>>,
    lines: Mutex<Vec<String>>,
}

fn millis(value: &Value) -> Option<i64> {
    value.as_i64()
}

impl<'a> World<'a> {
    pub fn new(story: &'a Value, lines: &Value, names: Names) -> Self {
        let home = tempfile::tempdir().unwrap();
        let at = |name: &str| text(home.path().join(name));
        let is_windows = story["platform"] == "win32";
        let root = at(match (story["kind"] == "npm", is_windows) {
            (true, true) => "npm/node_modules/agent-switch-board",
            (true, false) => "npm/lib/node_modules/agent-switch-board",
            _ => "share/asb/releases/1.26.0",
        });
        let directory = at("state/update");
        let new = format!("{}/9.9.9", root.rsplit_once('/').unwrap().0);
        let line = |name: &str, names: Names| {
            let line = lines[story["platform"].as_str().unwrap()][name][names as usize].as_str().unwrap();
            line.replace("<root>", &root).replace("<new>", &new).replace("<update>", &directory)
        };
        let process = |item: &Value| Process {
            pid: item["pid"].as_i64().unwrap() as i32,
            line: line(item["name"].as_str().unwrap(), names),
            old_line: line(item["name"].as_str().unwrap(), Names::Of1x),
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
        if !launcher.is_empty() && story["noLauncherFile"] != true {
            write(&launcher, "old launcher");
        }
        if story["npm"] == "path" {
            if is_windows {
                write(at("bin/npm.cmd"), "");
            } else {
                write_program(at("npm-cli.js"), "");
                symlink("../npm-cli.js", at("bin/npm")).unwrap();
            }
        }
        let world = Self {
            story,
            names,
            root,
            directory,
            launcher,
            clock: AtomicI64::new(1_000),
            is_new: AtomicBool::default(),
            answers_at: AtomicI64::new(i64::MAX),
            processes: processes.into(),
            calls: Mutex::default(),
            lines: Mutex::default(),
            home,
        };
        world.write_old();
        world.add_entry();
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
        if self.names == Names::Of2x {
            self.add_program(&self.root);
        }
    }

    /// An entry of the install that a copy cannot take.
    fn add_entry(&self) {
        let extra = format!("{}/x", self.root);
        let mode = |mode| fs::Permissions::from_mode(mode);
        match self.story["entry"].as_str() {
            Some("pipe") => rustix::fs::mkfifoat(rustix::fs::CWD, &extra, rustix::fs::Mode::RWXU).unwrap(),
            Some("socket") => drop(std::os::unix::net::UnixListener::bind(&extra).unwrap()),
            Some("file") => {
                write(&extra, "x");
                fs::set_permissions(&extra, mode(0)).unwrap();
            }
            Some(name) => {
                write(format!("{extra}/y"), "y");
                fs::set_permissions(&extra, mode(if name == "names" { 0o400 } else { 0 })).unwrap();
            }
            None => {}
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
        let changes = |name: &str| self.story["changes"].as_array().unwrap().iter().any(|change| change == name);
        if changes("build") {
            self.is_new.store(true, Relaxed);
            write(format!("{}/src/build.txt", self.root), NEW);
            self.add_program(&self.root);
        }
        if changes("launcher") && !self.launcher.is_empty() {
            write(&self.launcher, "new launcher");
        }
        if changes("gone") {
            fs::remove_file(format!("{}/README.md", self.root)).unwrap();
        }
        if changes("new") {
            self.is_new.store(true, Relaxed);
            write(format!("{}/new.txt", self.root), "new");
        }
    }

    /// The text with `/` and placeholders, and with the names of 1.26.0.
    fn plain(&self, text: &str) -> String {
        let text = text.replace('\\', "/").replace(&self.root, "<root>").replace(&self.directory, "<update>");
        let text = text.replace(self.home.path().to_str().unwrap(), "<home>");
        let node = if self.is_windows() { "C:/node/node.exe" } else { "/node/bin/node" };
        let mut text = text.replace("<root>/bin/asb-tray.exe -Open", OLD_TRAY);
        text = text.replace("spawn <root>/bin/asb-tray.exe ", "spawn powershell.exe ");
        text = text.replace("spawn <root>/scripts/asb ", &format!("spawn {node} "));
        for folder in ["package", "previous"].map(|name| format!("<update>/{NEW}/{name}")) {
            let new = format!("{folder}/scripts/asb --package install");
            text = text.replace(&new, &format!("{node} {folder}/scripts/asb-package.mjs install"));
        }
        for program in ["<root>/scripts/asb ", "<root>/bin/asb.exe "] {
            text = text.replace(program, &format!("{node} <root>/scripts/asb.mjs "));
        }
        // The board of an npm install.
        if text == "open <root>/scripts/asb" { format!("open {node} <root>/scripts/asb.mjs") } else { text }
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
            _ if line.ends_with("asb-package.mjs install") => {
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
            "pack-new" | "pack-old" if self.story["packs"][&step[5..]] == true => {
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
        let npm = match (self.story["npm"].as_str().unwrap(), is_windows) {
            ("next", true) => "C:/node/node_modules/npm/bin/npm-cli.js",
            ("next", false) => "/node/bin/node_modules/npm/bin/npm-cli.js",
            ("lib", true) => "C:/lib/node_modules/npm/bin/npm-cli.js",
            ("lib", false) => "/node/lib/node_modules/npm/bin/npm-cli.js",
            ("path", true) => "<home>/bin/node_modules/npm/bin/npm-cli.js",
            ("path", false) => "<home>/npm-cli.js",
            _ => "",
        };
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
                node: Some(if is_windows { "C:\\node\\node.exe" } else { "/node/bin/node" }),
                run: &runner,
                start: &|board| {
                    let line = [&[board.program], board.args].concat().join(" ");
                    let line = board.env.get("ASB_TRAY_ARGS").filter(|_| board.waits).unwrap_or(&line);
                    self.calls.lock().unwrap().push(self.plain(&format!("open {line}")));
                    let is_error = self.story["spawnError"] == true;
                    if is_error { Err(io::Error::from_raw_os_error(libc::EACCES)) } else { Ok(()) }
                },
                kill: &|pid, is_forced| {
                    let signal = if is_forced { "SIGKILL" } else { "SIGTERM" };
                    self.calls.lock().unwrap().push(format!("kill {pid} {signal}"));
                    self.end(pid, is_forced);
                },
                engine_build: &|| {
                    self.pass(self.story["replyMs"].as_i64().unwrap());
                    // As in the tests of 1.26.0: this engine needs no start command.
                    let is_alone = self.story["startsAlone"] == true
                        && (self.is_new.load(Relaxed) == (self.story["starts"]["old"] == Value::Null));
                    let answers = is_alone || self.clock.load(Relaxed) >= self.answers_at.load(Relaxed);
                    answers.then(|| if self.is_new.load(Relaxed) { NEW } else { OLD }.to_owned())
                },
                exists: &|file| self.plain(file) == npm,
                now: &|| self.clock.load(Relaxed),
                sleep: &|time| self.pass(Duration::as_millis(&time) as i64),
                proc_root: &proc_root,
                log: &|line| {
                    let mut line = line.replace(PROCESS_SCRIPT, "<script>");
                    for process in self.processes.lock().unwrap().iter() {
                        let (own, old) = (&process.line, &process.old_line);
                        line =
                            line.replace(&format!("{} {own}\r\n", process.pid), &format!("{} {old}\r\n", process.pid));
                    }
                    self.lines.lock().unwrap().push(self.plain(&line));
                },
            },
        );
        assert!(!Path::new(&format!("{}/{NEW}", self.directory)).exists());
        // So that the temporary folder can go away.
        let _ = fs::set_permissions(format!("{}/x", self.root), fs::Permissions::from_mode(0o700));
        Played {
            is_done: is_done.unwrap(),
            state: fs::read_to_string(format!("{}/state.json", self.directory)).unwrap(),
            installed: fs::read_to_string(format!("{}/src/build.txt", self.root)).unwrap(),
            calls: std::mem::take(&mut *self.calls.lock().unwrap()),
            lines: std::mem::take(&mut *self.lines.lock().unwrap()),
            clock: self.clock.load(Relaxed),
        }
    }
}
