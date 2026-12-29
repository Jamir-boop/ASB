//! A made-up system for the checks of `asb doctor`. No test runs a program or reads a file outside its temporary folder.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Mutex;

use asb::doctor::{BridgeState, DoctorOptions, Report, collect, format, main_with, with_system};
use asb_core::hook_install::HookResult;
use asb_core::hook_install::agy::DoctorRow;
use asb_core::js::Lossless;
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOptions, RunOutput};
use serde_json::{Value, json};
use tempfile::TempDir;

pub const HOME: &str = "/home/made-up";
pub const TRAY: &str = "/opt/asb/bin/asb-tray";
pub const OS_RELEASE: &str = "/etc/os-release";

pub fn probe(gtk: Option<[u32; 3]>, adw: Option<[u32; 3]>, tray_host: Option<bool>) -> String {
    json!({ "gtk": gtk, "adw": adw, "glib": [2, 84, 4], "trayHost": tray_host }).to_string()
}

pub struct Fake {
    pub platform: Platform,
    pub folder: TempDir,
    pub env: Env,
    /// The files that `read` and `exists` know.
    pub files: BTreeMap<String, String>,
    /// The stdout for each command line. `None` is a program that fails, and a line that is not here is a missing program.
    pub programs: BTreeMap<String, Option<String>>,
    /// The reply of `/api/phone`; `None` when no engine answers.
    pub phone: Option<Value>,
    /// `asb setup` leaves out the firewall part.
    pub has_phone_part: bool,
    /// `None` is a reader with an error.
    pub claude: Option<Vec<HookResult>>,
    pub codex: Option<Vec<HookResult>>,
    /// The readers of `asb doctor` itself, for the files of the temporary folder.
    pub has_own_hook_readers: bool,
    /// The request of `asb doctor` itself to the engine of `env`.
    pub has_own_phone_request: bool,
    pub starts_bun: bool,
    pub pi: Option<DoctorRow>,
    /// The command lines in their order.
    pub calls: Mutex<Vec<String>>,
    pub reads: RefCell<Vec<String>>,
    pub phone_requests: Cell<usize>,
}

impl Fake {
    pub fn empty(platform: Platform) -> Self {
        Self {
            platform,
            folder: tempfile::tempdir().unwrap(),
            env: Env::default(),
            files: BTreeMap::new(),
            programs: BTreeMap::new(),
            phone: None,
            has_phone_part: true,
            claude: Some(Vec::new()),
            codex: Some(Vec::new()),
            has_own_hook_readers: false,
            has_own_phone_request: false,
            starts_bun: true,
            pi: None,
            calls: Mutex::default(),
            reads: RefCell::default(),
            phone_requests: Cell::default(),
        }
    }

    pub fn path(&self, name: &str) -> String {
        self.folder.path().join(name).to_str().unwrap().to_owned()
    }

    /// The folder of the programs on PATH.
    pub fn bin(&self) -> String {
        self.path("bin")
    }

    /// Programs that nothing runs: the search finds them.
    pub fn install(&self, folder: &str, names: &[&str]) {
        fs::create_dir_all(self.path(folder)).unwrap();
        for name in names {
            write_program(self.folder.path().join(folder).join(name));
        }
    }

    pub fn set_env(&mut self, name: &str, value: &str) {
        self.env.insert(name.to_owned(), value.to_owned());
    }

    pub fn answer(&mut self, line: &str, stdout: &str) {
        self.programs.insert(line.to_owned(), Some(stdout.to_owned()));
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    pub fn with<T>(&self, work: impl FnOnce(&DoctorOptions) -> T) -> T {
        let home = self.env.get("HOME").map_or(HOME, String::as_str);
        let (programs, calls) = (&self.programs, &self.calls);
        let bridge = BridgeState { starts_bun: &|| self.starts_bun, pi: &|| Ok(self.pi.clone()) };
        let hooks = |hooks: &Option<Vec<HookResult>>| hooks.clone().ok_or_else(|| io::Error::other("made-up"));
        with_system((&self.env, home, self.platform), "/opt/asb", bridge, |own| {
            let phone = || {
                self.phone_requests.set(self.phone_requests.get() + 1);
                self.phone.clone().map(Lossless::from)
            };
            let (claude, codex) = (|| hooks(&self.claude), || hooks(&self.codex));
            work(&DoctorOptions {
                run: &|program, args, options| answer_of(programs, calls, program, args, options),
                read: &|file| {
                    self.reads.borrow_mut().push(file.to_owned());
                    Ok(self.files.get(file).cloned().unwrap_or_default())
                },
                exists: &|file| {
                    self.reads.borrow_mut().push(file.to_owned());
                    self.files.contains_key(file)
                },
                tray_program: TRAY,
                phone: match () {
                    () if self.has_own_phone_request => own.phone,
                    () => {
                        if self.has_phone_part {
                            Some(&phone)
                        } else {
                            None
                        }
                    }
                },
                user_name: &|| Ok("test-user".to_owned()),
                windows_version: &|| ("Windows 11 Pro".to_owned(), "10.0.26200".to_owned()),
                claude_hook: if self.has_own_hook_readers { own.claude_hook } else { &claude },
                codex_hook: if self.has_own_hook_readers { own.codex_hook } else { &codex },
                ..own
            })
        })
    }

    pub fn collect(&self) -> Report {
        self.with(|options| collect(options).unwrap())
    }

    pub fn lines(&self) -> Vec<String> {
        format(&self.collect())
    }

    /// The exit code and the lines; a line on stderr starts with `error: `.
    pub fn main(&self, args: &[&str]) -> (i32, Vec<String>) {
        let lines = RefCell::new(Vec::new());
        let log = |line: &str| lines.borrow_mut().push(line.to_owned());
        let log_error = |line: &str| lines.borrow_mut().push(format!("error: {line}"));
        let code = self.with(|options| main_with(args, options, &log, &log_error).unwrap());
        (code, lines.into_inner())
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.main(&["--json"]).1.join("\n")).unwrap()
    }
}

fn answer_of(
    programs: &BTreeMap<String, Option<String>>,
    calls: &Mutex<Vec<String>>,
    program: &str,
    args: &[&str],
    options: &RunOptions,
) -> Result<RunOutput, RunError> {
    assert_eq!(options.timeout.unwrap().as_secs(), 5);
    let line = [&[program], args].concat().join(" ");
    let reply = programs.get(&line).cloned();
    calls.lock().unwrap().push(line);
    match reply {
        Some(Some(stdout)) => Ok(RunOutput { stdout, ..RunOutput::default() }),
        // The text of a failed program does not count.
        Some(None) => Err(RunError { exit_code: Some(1), stdout: "running\n".to_owned(), ..RunError::default() }),
        None => Err(RunError { code: Some("ENOENT".to_owned()), ..RunError::default() }),
    }
}

pub fn write_program(file: impl AsRef<Path>) {
    fs::write(&file, "#!/bin/sh\nexit 99\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
}
