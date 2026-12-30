//! `asb asb-update <JSON>`: the detached updater of the machine group (port of `scripts/asb-update.mjs`). The engine, or the script of the package for an
//! engine of 1.x, starts it from the package that came from a member, so it runs outside the install that it replaces. It installs that package,
//! restarts the engine, and opens the board again if it was open. When the new engine does not start, it installs a copy of the old ASB again. Its output is in
//! `<state dir>/update/update.log`.
//!
//! The old and the new ASB can be 1.26.0 or 2.x: a folder with `bin/asb` starts its own programs, and each other one needs Node.js.

use std::cell::OnceCell;
use std::fmt;
use std::io;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::Duration;

use asb_core::folder::{is_file, read_dir_entries, read_dir_sorted};
use asb_core::js::{self, Lossless};
use asb_core::machine_group::{object, text, text_of};
use asb_core::machine_update::write_update_state;
use asb_core::path::{self, join, posix, win32};
use asb_core::platform::{Env, Platform, env_text};
use asb_core::platform_paths::find_executable;
use asb_core::process::{RunOptions, Runner, error_code, ignored_output, run_command, start};
use asb_core::program::{self, Origin};
use asb_core::resume::detach;
use asb_core::runtime_text::{read_file, read_text, spawn_message};
use asb_core::safe_file::{create_dir, remove_all};
use asb_engine::instance::{RequestOptions, find_running_service, request_instance};
use asb_engine::update::InstallKind;
use regex::Regex;
use tokio::task::LocalSet;

use crate::package::{
    KeptInstall, PackageOptions, check_npm_node, copy_folder, find_node, is_hex, tree_files, unpack_programs,
};

/// No double quotes: Windows PowerShell 5.1 drops them from -Command.
pub const PROCESS_SCRIPT: &str = "Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -and $_.CommandLine.IndexOf($env:ASB_UPDATE_ROOT, [StringComparison]::OrdinalIgnoreCase) -ge 0 } | ForEach-Object { '{0} {1}' -f $_.ProcessId, $_.CommandLine }";
/// A detached child has no console, and powershell.exe then exits at once. A short PowerShell starts the tray of 1.26.0 with Start-Process instead.
const TRAY_START_ARGUMENTS: [&str; 4] = [
    "-NoProfile",
    "-NonInteractive",
    "-Command",
    "Start-Process -FilePath powershell.exe -ArgumentList $env:ASB_TRAY_ARGS -WindowStyle Hidden",
];
pub const WENT_BACK: &str = "The new version did not start. This machine uses the old version again.";
pub const NOT_BACK: &str = "The new version did not start, and ASB cannot install the old one again.";
const NOT_INSTALLED: &str = "The installation failed.";

const COMMAND_LIMIT: Duration = Duration::from_secs(120);
const INSTALL_LIMIT: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_millis(500);
const ENGINE_LIMIT_MS: i64 = 60_000;
const STOP_LIMIT_MS: i64 = 30_000;
const CLOSE_LIMIT_MS: i64 = 10_000;

/// A command line, with a space after each argument on Linux, belongs to a process of this kind. Each kind has the names of 1.26.0 and of 2.x.
type ProcessKind = fn(&str) -> bool;

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a constant pattern")
}

fn is_board(line: &str) -> bool {
    static BOARD: LazyLock<Regex> =
        LazyLock::new(|| pattern(r#"asb-board\.py|[\\/]bin[\\/]asb-board(?:\.exe)?"?(?: |$)"#));
    BOARD.is_match(line)
}

/// The engine, its relay, and its Windows tray. A tray with -Open only opens the board and ends.
fn is_engine(line: &str) -> bool {
    static ENGINE: LazyLock<Regex> = LazyLock::new(|| {
        pattern(concat!(
            r#"asb(?:-engine)?\.mjs"? (?:(?:engine|service) )?run|relay\.js"#,
            r#"|[\\/]bin[\\/]asb(?:-musl)?(?:\.exe)?"? (?:(?:engine|service) run|bridge-process relay)"#
        ))
    });
    static TRAY: LazyLock<Regex> = LazyLock::new(|| pattern(r"asb-tray\.(?:ps1|exe)"));
    static OPENS_BOARD: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^[^\n\r\u{2028}\u{2029}]* -Open[\s\u{feff}--\u{85}]*$"));
    ENGINE.is_match(line) || TRAY.find_iter(line).any(|tray| !OPENS_BOARD.is_match(&line[tray.end()..]))
}

/// The Windows helpers of a board: the Start menu command, its launcher, and the follow mode. Their working folder can be the npm folder.
fn is_board_helper(line: &str) -> bool {
    static HELPER: LazyLock<Regex> = LazyLock::new(|| {
        pattern(concat!(
            r#"asb-tray\.(?:ps1|exe)|asb\.mjs"?[\s\u{feff}--\u{85}]*$|asb-desktop\.mjs"#,
            r#"|[\\/]bin[\\/]asb\.exe"?(?:[\s\u{feff}--\u{85}]*$| --follow)"#
        ))
    });
    HELPER.is_match(line)
}

/// An error with the sentence that the board shows. The raw text of another error is only in the log.
#[derive(Debug)]
struct StepError(&'static str);

impl fmt::Display for StepError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for StepError {}

fn step(text: &'static str) -> io::Error {
    io::Error::other(StepError(text))
}

fn sentence_of(error: &io::Error) -> &'static str {
    error.get_ref().and_then(|inner| inner.downcast_ref::<StepError>()).map_or(NOT_INSTALLED, |step| step.0)
}

/// The JSON argument.
#[derive(Clone, Debug)]
pub struct UpdatePlan {
    pub kind: InstallKind,
    /// The folder of the install.
    pub root: String,
    /// The command of a per-user install; empty for npm.
    pub launcher: String,
    /// The folder of the saved state and the packages.
    pub directory: String,
    /// The new build and the old one.
    pub build: String,
    pub from: String,
    /// The engine that started the update.
    pub pid: f64,
}

impl UpdatePlan {
    /// `None` for a value that no engine writes. The build names a folder that the updater deletes.
    pub fn read(value: &Lossless) -> Option<Self> {
        let field = |name: &str| text_of(value.get(name));
        let kind = match &*field("kind")? {
            "user" => InstallKind::User,
            "npm" => InstallKind::Npm,
            _ => return None,
        };
        let Some(Lossless::Number(pid)) = value.get("pid") else { return None };
        Some(Self {
            kind,
            root: field("root")?,
            launcher: field("launcher")?,
            directory: field("directory")?,
            build: field("build").filter(|build| is_hex(build, 40))?,
            from: field("from")?,
            pid: *pid,
        })
    }
}

/// A program that the updater starts and does not read: the board.
#[derive(Clone, Copy, Debug)]
pub struct BoardStart<'a> {
    pub program: &'a str,
    pub args: &'a [&'a str],
    pub env: &'a Env,
    /// Waits for its end; else it is detached.
    pub waits: bool,
}

/// What the updater uses. Tests give their own values.
#[derive(Clone, Copy)]
pub struct UpdaterTools<'a> {
    pub platform: Platform,
    pub env: &'a Env,
    pub home: &'a str,
    /// The system of this machine, as `asb_engine::group::version::system_name` gives it.
    pub system: &'a str,
    /// The program of a Node.js, for npm and for 1.26.0.
    pub node: Option<&'a str>,
    pub run: Runner<'a>,
    pub start: &'a dyn Fn(BoardStart<'_>) -> io::Result<()>,
    /// Ends a process on Linux, by force when asked.
    pub kill: &'a dyn Fn(i32, bool),
    /// The build of the engine that answers now.
    pub engine_build: &'a dyn Fn() -> Option<String>,
    /// For the search of npm.
    pub exists: &'a dyn Fn(&str) -> bool,
    pub now: &'a dyn Fn() -> i64,
    pub sleep: &'a dyn Fn(Duration),
    pub proc_root: &'a str,
    pub log: &'a dyn Fn(&str),
}

struct Updater<'a> {
    plan: &'a UpdatePlan,
    tools: UpdaterTools<'a>,
    /// The folder of this build, with the package and the copy of the old ASB.
    folder: String,
    previous: String,
    /// The engine was the main process of the user service.
    is_service: bool,
    /// For the way back to 1.26.0 on a PC with no Node.js.
    kept: OnceCell<KeptInstall>,
}

impl Updater<'_> {
    fn is_windows(&self) -> bool {
        self.tools.platform.is_windows()
    }

    /// `paths.join`: a path for a command.
    fn path(&self, parts: &[&str]) -> String {
        if self.is_windows() { win32::join(parts) } else { posix::join(parts) }
    }

    /// The folder `levels` above the install.
    fn above_root(&self, levels: usize) -> String {
        let parts = [&[self.plan.root.as_str()], &[".."; 3][..levels]].concat();
        if self.is_windows() { win32::resolve(self.tools.home, &parts) } else { posix::resolve("/", &parts) }
    }

    fn log_error(&self, error: &io::Error) {
        let text = error.to_string();
        // This one has its class in its text (`refuse_pipe` of the package).
        let class = if text.starts_with("SystemError [") { "" } else { "Error: " };
        (self.tools.log)(&format!("{class}{text}"));
    }

    fn run(&self, command: &[&str], vars: &[(&str, &str)], limit: Duration) -> io::Result<String> {
        let log = self.tools.log;
        log(&format!("> {}", command.join(" ")));
        let mut env = self.tools.env.clone();
        env.extend(vars.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
        let options = RunOptions {
            env: Some(&env),
            cwd: Some(self.tools.home),
            timeout: Some(limit),
            max_buffer: 16 * 1024 * 1024,
            windows_hide: true,
            ..RunOptions::default()
        };
        match (self.tools.run)(command[0], &command[1..], &options) {
            Ok(output) => {
                log(&format!("{}{}", output.stdout, output.stderr));
                Ok(output.stdout)
            }
            Err(error) => {
                log(&format!("{}{}{}", error.stdout, error.stderr, error.message));
                Err(io::Error::other(error))
            }
        }
    }

    fn node(&self) -> &str {
        self.tools.node.unwrap_or("node")
    }

    /// The folder is an ASB 2.x with its programs.
    fn has_programs(&self, folder: &str) -> bool {
        is_file(&join(&[folder, "bin", if self.is_windows() { "asb.exe" } else { "asb" }]))
    }

    /// The start of the ASB in this folder: its program, or `None` for 1.26.0. On Linux `scripts/asb` chooses the program that runs on this system.
    fn own_command(&self, folder: &str) -> Option<String> {
        let program: &[&str] = if self.is_windows() { &["bin", "asb.exe"] } else { &["scripts", "asb"] };
        self.has_programs(folder).then(|| self.path(&[&[folder], program].concat()))
    }

    /// The ASB command of the install, which can be the old or the new ASB.
    fn command(&self) -> Vec<String> {
        let UpdatePlan { root, launcher, .. } = self.plan;
        if !launcher.is_empty() {
            return vec![launcher.clone()];
        }
        match self.own_command(root) {
            Some(program) => vec![program],
            None => vec![self.node().to_owned(), self.path(&[root, "scripts", "asb.mjs"])],
        }
    }

    fn asb(&self, args: &[&str]) -> io::Result<()> {
        let command = self.command();
        let command: Vec<&str> = command.iter().map(String::as_str).chain(args.iter().copied()).collect();
        self.run(&command, &[], COMMAND_LIMIT).map(drop)
    }

    fn systemctl(&self, args: &[&str]) -> io::Result<String> {
        self.run(&[&["systemctl", "--user"], args].concat(), &[], COMMAND_LIMIT)
    }

    /// Checks one time before the first wait, and a last time when the time is over.
    fn until(&self, limit_ms: i64, check: impl Fn() -> io::Result<bool>) -> io::Result<bool> {
        let end = (self.tools.now)() + limit_ms;
        loop {
            if check()? {
                return Ok(true);
            }
            if (self.tools.now)() >= end {
                return Ok(false);
            }
            (self.tools.sleep)(POLL);
        }
    }

    /// The IDs of the processes of this install.
    fn processes(&self, is_kind: ProcessKind) -> io::Result<Vec<i32>> {
        let root = &self.plan.root;
        if self.is_windows() {
            let command = ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", PROCESS_SCRIPT];
            let lines = self.run(&command, &[("ASB_UPDATE_ROOT", root)], COMMAND_LIMIT)?;
            let lines = lines.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line));
            let id = |line: &str| line.split_once(' ').and_then(|(id, _)| process_id(id));
            return Ok(lines.filter(|line| is_kind(line)).filter_map(id).collect());
        }
        // A new version of a per-user install has its own folder next to the old one.
        let scope = if self.plan.kind == InstallKind::User { path::dirname(root) } else { root };
        let is_own = |id: &String| {
            let line = read_text(join(&[self.tools.proc_root, id, "cmdline"])).unwrap_or_default().replace('\0', " ");
            line.contains(&format!("{scope}/")) && is_kind(&line)
        };
        let names = read_dir_sorted(self.tools.proc_root)?.into_iter();
        let ids = names.filter(|name| process_id(name).is_some()).filter(is_own);
        Ok(ids.filter_map(|name| process_id(&name)).collect())
    }

    fn end_processes(&self, ids: &[i32], is_forced: bool) {
        for id in ids {
            if self.is_windows() {
                // No /T: this updater can be a descendant of the old tray.
                let id = id.to_string();
                let force: &[&str] = if is_forced { &["/F"] } else { &[] };
                let _ = self.run(&[&["taskkill"], force, &["/PID", &id]].concat(), &[], COMMAND_LIMIT);
            } else {
                (self.tools.kill)(*id, is_forced);
            }
        }
    }

    /// Waits until no process of this kind is left, and ends each one that is there by force when asked.
    fn wait_for_end(&self, is_kind: ProcessKind, is_forced: bool, limit_ms: i64) -> io::Result<bool> {
        self.until(limit_ms, || {
            let ids = self.processes(is_kind)?;
            if is_forced {
                self.end_processes(&ids, true);
            }
            Ok(ids.is_empty())
        })
    }

    fn npm_cli(&self) -> io::Result<String> {
        const CLI: [&str; 4] = ["node_modules", "npm", "bin", "npm-cli.js"];
        let folder =
            |file: &str| (if self.is_windows() { win32::dirname(file) } else { posix::dirname(file) }).to_owned();
        let below = |folder: &str, parts: &[&str]| self.path(&[&[folder], parts, &CLI].concat());
        let mut candidates = Vec::new();
        if let Some(node) = self.tools.node {
            candidates.extend([below(&folder(node), &[]), below(&folder(node), &["..", "lib"])]);
        }
        if let Some(npm) = find_executable("npm", self.tools.platform, self.tools.env).unwrap_or_default() {
            candidates.push(if self.is_windows() {
                below(&folder(&npm), &[])
            } else {
                std::fs::canonicalize(npm)?.to_string_lossy().into_owned()
            });
        }
        let found = candidates.into_iter().find(|file| (self.tools.exists)(file));
        found.filter(|_| self.tools.node.is_some()).ok_or_else(|| step("ASB did not find npm."))
    }

    /// `is_forced` is for a new engine that hangs, or that cannot run its own stop command.
    fn stop_engine(&self, is_forced: bool) -> io::Result<()> {
        if self.is_service {
            let _ = self.systemctl(&["stop", "asb.service"]);
            // An engine that crashed again and again used up the start limit of the unit, and systemd would refuse the old engine too.
            let _ = self.systemctl(&["reset-failed", "asb.service"]);
        } else {
            let stopped = self.asb(&["engine", "stop"]);
            if !is_forced {
                stopped?;
            }
        }
        if self.wait_for_end(is_engine, is_forced, STOP_LIMIT_MS)? {
            return Ok(());
        }
        Err(step("The old ASB engine did not stop."))
    }

    fn close_boards(&self, ids: &[i32]) -> io::Result<()> {
        let open = || -> io::Result<Vec<i32>> {
            Ok(self.processes(is_board)?.into_iter().filter(|id| ids.contains(id)).collect())
        };
        for is_forced in [false, true] {
            self.end_processes(&open()?, is_forced);
            if self.until(CLOSE_LIMIT_MS, || Ok(open()?.is_empty()))? {
                break;
            }
        }
        Ok(())
    }

    /// npm makes a link of a folder, so it gets an archive. The old and the new archive can have the same name.
    fn pack(&self, npm: &str, from: &str, is_back: bool) -> io::Result<String> {
        let packed = join(&[&self.folder, if is_back { "old" } else { "new" }]);
        create_dir(&packed, 0o777)?;
        self.run(&[self.node(), npm, "pack", from, "--pack-destination", &packed], &[], INSTALL_LIMIT)?;
        let name = read_dir_sorted(&packed)?.into_iter().find(|name| name.ends_with(".tgz"));
        name.map(|name| join(&[&packed, &name])).ok_or_else(|| step("ASB cannot make its npm package."))
    }

    /// Installs the ASB of this folder: the new package, or (with `is_back`) the copy of the old one.
    fn install(&self, from: &str, is_back: bool) -> io::Result<()> {
        let UpdatePlan { kind, root, .. } = self.plan;
        let npm = if *kind == InstallKind::Npm { Some(self.npm_cli()?) } else { None };
        if !is_back && !self.has_programs(from) {
            unpack_programs(from, self.tools.system)?;
        }
        let archive = npm.as_ref().map(|npm| self.pack(npm, from, is_back)).transpose()?;
        if self.is_windows() || is_back {
            self.stop_engine(is_back)?;
        }
        if self.is_windows() {
            // npm cannot replace a folder that is the working folder of a process, and the Start menu link starts a board there.
            self.close_boards(&self.processes(is_board)?)?;
            self.wait_for_end(is_board_helper, true, CLOSE_LIMIT_MS)?;
        }
        if let (Some(npm), Some(archive)) = (&npm, &archive) {
            let prefix = self.above_root(if self.is_windows() { 2 } else { 3 });
            let options = ["--offline", "--no-audit", "--no-fund"];
            let command =
                [&[self.node(), npm, "install", "-g", "--prefix", &prefix], &options[..], &[archive]].concat();
            return self.run(&command, &[], INSTALL_LIMIT).map(drop);
        }
        if let Some(kept) = self.kept.get().filter(|_| is_back) {
            return kept.restore(root, from);
        }
        // <data>/asb/releases/<version>
        let data = self.above_root(3);
        let script = join(&[from, "scripts", "asb-package.mjs"]);
        let own = self.own_command(from);
        let command = match &own {
            Some(program) => vec![program, "--package", "install"],
            None => vec![self.node(), &script, "install"],
        };
        self.run(&command, &[("XDG_DATA_HOME", &data)], INSTALL_LIMIT).map(drop)
    }

    fn restart(&self) -> io::Result<()> {
        if self.is_windows() {
            return self.asb(&["engine", "install"]);
        }
        if self.is_service {
            return self.systemctl(&["restart", "asb.service"]).map(drop);
        }
        self.asb(&["engine", "stop"])?;
        self.asb(&["engine", "start"])
    }

    fn answers(&self, build: &str) -> io::Result<bool> {
        self.until(ENGINE_LIMIT_MS, || Ok((self.tools.engine_build)().as_deref() == Some(build)))
    }

    /// The install changed the launcher or a file of the old ASB. A failed installer can leave both as they were.
    fn is_replaced(&self, old_launcher: &[u8]) -> io::Result<bool> {
        let UpdatePlan { root, launcher, .. } = self.plan;
        if !launcher.is_empty() && read_file(launcher).ok().as_deref() != Some(old_launcher) {
            return Ok(true);
        }
        let is_changed = |name: &String| {
            read_file(join(&[&self.previous, name]))
                .is_ok_and(|old| read_file(join(&[root, name])).ok().as_ref() != Some(&old))
        };
        Ok(tree_files(&self.previous)?.iter().any(is_changed))
    }

    /// Installs the old ASB again. The result is the sentence of the update.
    fn go_back(&self) -> &'static str {
        let answers = || {
            self.install(&self.previous, true)?;
            let _ = self.restart();
            self.answers(&self.plan.from)
        };
        match answers() {
            Ok(true) => WENT_BACK,
            Ok(false) => NOT_BACK,
            Err(error) => {
                self.log_error(&error);
                NOT_BACK
            }
        }
    }

    fn open_board(&self) {
        let UpdaterTools { env, start, log, .. } = self.tools;
        let root = &self.plan.root;
        let tray = self.path(&[root, "bin", "asb-tray.exe"]);
        let command = self.command();
        let args: Vec<&str> = command[1..].iter().map(String::as_str).collect();
        let mut tray_env = env.clone();
        let board = if !self.is_windows() {
            BoardStart { program: &command[0], args: &args, env, waits: false }
        } else if self.has_programs(root) {
            // The same start as the Start menu link.
            BoardStart { program: &tray, args: &["-Open"], env, waits: false }
        } else {
            let script = win32::join(&[root, "scripts", "asb-tray.ps1"]);
            let start = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File";
            tray_env.insert("ASB_TRAY_ARGS".into(), format!("{start} \"{script}\" \"{}\" -Open", self.node()));
            BoardStart { program: "powershell.exe", args: &TRAY_START_ARGUMENTS, env: &tray_env, waits: true }
        };
        if let Err(error) = start(board) {
            log(&spawn_message(&error, board.program));
        }
    }

    /// Copies the old ASB, installs the new one, and waits for its engine. `old_launcher` gets the launcher when the copy is complete.
    fn update(&self, boards: &mut Vec<i32>, old_launcher: &mut Option<Vec<u8>>) -> io::Result<()> {
        let UpdatePlan { root, launcher, build, .. } = self.plan;
        *boards = self.processes(is_board)?;
        copy_folder(root, &self.previous)?;
        if self.plan.kind == InstallKind::User && self.tools.node.is_none() && !self.has_programs(root) {
            let mut env = self.tools.env.clone();
            env.insert("XDG_DATA_HOME".into(), self.above_root(3));
            let _ = self.kept.set(KeptInstall::read(&env, self.tools.home)?);
        }
        *old_launcher = Some(if launcher.is_empty() { Vec::new() } else { read_file(launcher)? });
        // With a slash at its end, as 1.26.0 finds its own package. The log shows it.
        self.install(&join(&[&self.folder, "package", "/"]), false)?;
        // The check below decides: a slow start can make the command fail.
        let _ = self.restart();
        if self.answers(build)? { Ok(()) } else { Err(step("The new ASB engine did not start.")) }
    }

    /// An engine must always run after an update, also an old one, and a board when one was open.
    fn finish(&self, boards: &[i32], has_failed: bool) -> io::Result<()> {
        if has_failed {
            // With a running engine this command starts nothing.
            let _ = self.asb(&["engine", "start"]);
        }
        if boards.is_empty() {
            return Ok(());
        }
        // A board of the same version keeps its old code when it finds the new engine, so it closes here.
        if !has_failed {
            self.close_boards(boards)?;
        }
        if !has_failed || self.processes(is_board)?.is_empty() {
            self.open_board();
        }
        Ok(())
    }

    /// Deletes the package and the copy. A busy file gets five more tries, as in Node.js.
    fn clean_up(&self) -> io::Result<()> {
        if self.is_windows() {
            // Windows deletes no program that runs, and this one runs in the folder. So its rest goes at the end of the next update.
            let folders = read_dir_entries(&self.plan.directory)?.into_iter();
            for folder in folders.filter(|entry| entry.file_type.is_dir() && is_hex(&entry.name, 40)) {
                let _ = remove_all(join(&[&self.plan.directory, &folder.name]));
            }
            return Ok(());
        }
        let mut tries = 0;
        loop {
            let removed = remove_all(&self.folder);
            let is_busy = |error: &io::Error| {
                matches!(&*error_code(error), "EBUSY" | "EMFILE" | "ENFILE" | "ENOTEMPTY" | "EPERM")
            };
            if tries == 5 || !removed.as_ref().is_err_and(is_busy) {
                return removed;
            }
            tries += 1;
            (self.tools.sleep)(Duration::from_millis(100) * tries);
        }
    }
}

/// A process ID of 1 to 2^31 - 1.
fn process_id(text: &str) -> Option<i32> {
    let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
    text.parse().ok().filter(|id| is_number && *id > 0)
}

/// True when the new version runs. An error comes only from a state that ASB cannot save, or from the clean-up.
pub fn run_update(plan: &UpdatePlan, tools: UpdaterTools<'_>) -> io::Result<bool> {
    let started_at_ms = (tools.now)();
    let folder = join(&[&plan.directory, &plan.build]);
    let mut updater = Updater {
        plan,
        tools,
        previous: join(&[&folder, "previous"]),
        folder,
        is_service: false,
        kept: OnceCell::new(),
    };
    if !updater.is_windows() {
        let main = updater.systemctl(&["show", "-p", "MainPID", "--value", "asb.service"]).unwrap_or_default();
        updater.is_service = js::trim(&main) == js::number_text(plan.pid);
    }
    let (mut boards, mut old_launcher) = (Vec::new(), None);
    let mut error = "";
    if let Err(cause) = updater.update(&mut boards, &mut old_launcher) {
        updater.log_error(&cause);
        let is_replaced = old_launcher.map_or(Ok(false), |launcher| updater.is_replaced(&launcher))?;
        error = if is_replaced { updater.go_back() } else { sentence_of(&cause) };
    }
    let state = object([
        ("state", text(if error.is_empty() { "done" } else { "failed" })),
        ("build", text(&plan.build)),
        ("from", text(&plan.from)),
        ("startedAtMs", Lossless::Number(started_at_ms as f64)),
        ("error", text(error)),
    ]);
    write_update_state(&plan.directory, &state)?;
    if let Err(cause) = updater.finish(&boards, !error.is_empty()) {
        updater.log_error(&cause);
    }
    updater.clean_up()?;
    Ok(error.is_empty())
}

fn start_board(board: BoardStart<'_>) -> io::Result<()> {
    let mut command = Command::new(board.program);
    command.args(board.args).env_clear().envs(board.env).stdin(Stdio::null());
    command.stdout(ignored_output()?).stderr(ignored_output()?);
    if !board.waits {
        detach(&mut command);
        return start(&mut command).map(drop);
    }
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(
        &mut command,
        windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
    );
    start(&mut command)?.wait().map(drop)
}

#[cfg(unix)]
fn kill(id: i32, is_forced: bool) {
    use rustix::process::{Pid, Signal, kill_process};
    if let Some(id) = Pid::from_raw(id) {
        // It can have ended by itself.
        let _ = kill_process(id, if is_forced { Signal::KILL } else { Signal::TERM });
    }
}

/// Windows has `taskkill`.
#[cfg(not(unix))]
fn kill(_id: i32, _is_forced: bool) {}

/// The program of a Node.js, at the places of the launcher of 1.26.0. For npm each Node.js 20 or later is good. A per-user install needs one only for the
/// way back to 1.26.0, so that one passes the whole check of 1.26.0.
fn node_program(kind: InstallKind, env: &Env, home: &str, platform: Platform) -> Option<String> {
    if platform == Platform::Linux {
        let (board, features) = (String::new, |_: &Env| Ok(()));
        let mut options = PackageOptions::new("", env, Ok(home), "", &board, &features);
        if kind == InstallKind::Npm {
            options.check_node = &check_npm_node;
        }
        return find_node(&options).map(|node| node.program);
    }
    let of_env = Some(env_text(env, "ASB_NODE")).filter(|node| path::is_absolute(node) && is_file(node));
    of_env.map(str::to_owned).or_else(|| find_executable("node", platform, env).ok().flatten())
}

/// 1.26.0 reads the version of the new package when the updater loads. So a damaged file ends the program before its first step and with no saved state, and the
/// engine says that the update did not finish.
fn check_package(file: &str) -> io::Result<()> {
    let info = read_text(file)?;
    match js::parse_lossless(&info) {
        Err(error) => program::uncaught(Origin::Exception, "SyntaxError", &error.to_string()),
        Ok(Lossless::Null) => {
            let message = "Cannot read properties of null (reading 'version')";
            program::uncaught(Origin::Exception, "TypeError", message)
        }
        Ok(_) => Ok(()),
    }
}

/// `asb asb-update <JSON>`. The result is the exit code.
pub fn main(args: &[&str], (env, home, platform): (&Env, &str, Platform), system: &str) -> io::Result<i32> {
    let json = args.first().copied().unwrap_or("undefined");
    let value = js::parse_lossless(json)
        .unwrap_or_else(|error| program::uncaught(Origin::Exception, "SyntaxError", &error.to_string()));
    let Some(plan) = UpdatePlan::read(&value) else {
        return Err(io::Error::other("ASB cannot read this update."));
    };
    check_package(&join(&[&plan.directory, &plan.build, "package", "package.json"]))?;
    // The programs of the updater start in the home folder, and it can run in a folder that it replaces.
    let _ = std::env::set_current_dir(home);
    let runtime = asb_engine::runtime()?;
    let engine_build = || {
        let build = async {
            let service = find_running_service(env, platform, home).await?;
            let options = RequestOptions { timeout: Duration::from_secs(5), ..RequestOptions::default() };
            let reply = request_instance(&service, "/api/group", options).await.ok()?;
            text_of(reply.body.get("self")?.get("asbBuild"))
        };
        LocalSet::new().block_on(&runtime, build)
    };
    let node = node_program(plan.kind, env, home, platform);
    let is_done = run_update(
        &plan,
        UpdaterTools {
            platform,
            env,
            home,
            system,
            node: node.as_deref(),
            run: &run_command,
            start: &start_board,
            kill: &kill,
            engine_build: &engine_build,
            exists: &|file| std::fs::metadata(file).is_ok(),
            now: &js::now_ms,
            sleep: &std::thread::sleep,
            proc_root: "/proc",
            log: &program::log,
        },
    )?;
    Ok(if is_done { 0 } else { 1 })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// `test/machine-update.test.mjs:518`: the PowerShell that starts the tray of 1.26.0 has a console with no window.
    #[test]
    fn the_tray_starts_with_no_window() {
        let folder = tempfile::tempdir().unwrap();
        let [script, seen] =
            ["window.ps1", "seen.txt"].map(|name| folder.path().join(name).to_str().unwrap().to_owned());
        let text = r#"$own = Add-Type -PassThru -Name Own -MemberDefinition '[DllImport("kernel32.dll")] public static extern IntPtr GetConsoleWindow();'
[IO.File]::WriteAllText($env:ASB_TEST_SEEN, [string]$own::GetConsoleWindow())"#;
        std::fs::write(&script, text).unwrap();
        let mut env = asb_core::platform::current_env();
        env.insert("ASB_TEST_SEEN".into(), seen.clone());
        let args = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", &script];
        start_board(BoardStart { program: "powershell.exe", args: &args, env: &env, waits: true }).unwrap();
        assert_eq!(std::fs::read_to_string(seen).unwrap(), "0");
    }
}
