//! A made-up system for the features and for setup: a made-up ASB Bridge, engine, service, and doctor, and the real hook commands on made-up files.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use asb::agent::hooks::{HookReply, HookSetup};
use asb::bridge_install::{
    ClaudeStatus, CodexResult, CodexStatus, OpencodeStatus, PiExtension, PiInstall, PiStatus, SkillState,
};
use asb::distros::Mode;
use asb::doctor::{Check, Commands, Report, System};
use asb::features::bridge::{Bridge, BridgeState, RemovedApps};
use asb::features::{self, FeatureContext, Hook, run_hook};
use asb::instance::{ServiceRuntime, read_service_runtime};
pub use asb::panel::PANEL_UUID;
use asb::panel::{format_string_list, parse_string_list};
use asb::setup::{self, SetupOptions};
use asb_core::folder::read_dir_sorted;
use asb_core::js::Lossless;
use asb_core::linux_system::BoardCheck;
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOutput};
use serde_json::{Value, json};
use tokio::task::LocalSet;

/// The package.
pub const ROOT: &str = "/opt/asb-test";
/// The program in the firewall rule of Windows.
pub const PROGRAM: &str = r"C:\Program Files\ASB\bin\asb.exe";

/// ASB Bridge as the baseline shows it. Its `results` has the text of each error, by the target.
#[derive(Default)]
pub struct FakeBridge {
    /// Not an object: the status has this error.
    pub state: RefCell<Value>,
    pub results: Value,
    /// An install and a removal of the Pi extension change the state.
    pub keeps_pi: bool,
    /// The targets of each install and removal.
    pub calls: RefCell<Vec<String>>,
    pub status_calls: Cell<usize>,
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn skill(value: &Value) -> SkillState {
    match value.as_str().unwrap() {
        "ok" => SkillState::Ok,
        "modified" => SkillState::Modified,
        "foreign" => SkillState::Foreign,
        _ => SkillState::Missing,
    }
}

impl FakeBridge {
    fn call(&self, target: &str, line: String) -> io::Result<()> {
        self.calls.borrow_mut().push(line);
        self.results[target].as_str().map_or(Ok(()), |error| Err(io::Error::other(error.to_owned())))
    }
}

impl Bridge for FakeBridge {
    fn status(&self) -> io::Result<BridgeState> {
        self.status_calls.set(self.status_calls.get() + 1);
        let state = self.state.borrow().clone();
        if let Some(error) = state.as_str() {
            return Err(io::Error::other(error.to_owned()));
        }
        let warning = |value: &Value| value["warning"].as_str().map(|text| &*text.to_owned().leak());
        let codex = |codex: &Value| CodexStatus {
            home: text(&codex["home"]),
            has_marketplace: false,
            marketplace_source: None,
            is_installed: codex["plugin"]["installed"] == true,
            is_enabled: false,
            versions: Vec::new(),
            expected_version: None,
            version_matches: false,
            trusts_session_start: false,
            trusts_session_end: false,
            skill: SkillState::Missing,
            skill_current: None,
            old_plugin: false,
            warning: warning(codex),
            state_files: 0,
        };
        let (claude, opencode) = (&state["claude"], &state["opencode"]);
        Ok(BridgeState {
            codex: state["codex"].as_array().unwrap().iter().map(codex).collect(),
            claude: (claude["detected"] == true).then(|| ClaudeStatus {
                home: text(&claude["home"]),
                detected: true,
                skill: skill(&claude["skill"]),
                skill_current: None,
                version: None,
                requirement: "",
            }),
            opencode: (opencode["detected"] == true).then(|| OpencodeStatus {
                config: text(&opencode["config"]),
                detected: true,
                plugin: skill(&opencode["plugin"]),
                version: Lossless::Null,
                expected_version: None,
                version_matches: false,
                skill: SkillState::Missing,
                skill_current: None,
                claude_config_dir: String::new(),
                state_dir: String::new(),
                opencode_version: None,
                warning: warning(opencode),
                live_receivers: 0,
                live_receiver_sessions: Vec::new(),
            }),
            is_agy_registered: state["agy"]["registered"] == true,
            pi: self.pi()?,
        })
    }

    fn is_agy_registered(&self) -> io::Result<bool> {
        Ok(self.state.borrow()["agy"]["registered"] == true)
    }

    fn pi(&self) -> io::Result<PiStatus> {
        let pi = &self.state.borrow()["pi"];
        Ok(PiStatus {
            detected: pi["detected"] == true,
            bun: true,
            directory: text(&pi["directory"]),
            extension: match pi["extension"].as_str().unwrap() {
                "current" => PiExtension::Current,
                "old" => PiExtension::Old,
                "modified" => PiExtension::Modified,
                _ => PiExtension::Missing,
            },
            version: Lossless::Null,
            live_receivers: 0,
            live_receiver_sessions: Vec::new(),
        })
    }

    fn install_codex(&self, home: &str) -> io::Result<Option<CodexResult>> {
        self.call(home, format!("install codex {home}"))?;
        let home = home.to_owned();
        Ok(Some(match self.results["skipped"][&home].as_str() {
            Some(warning) => CodexResult::Skipped { home, warning: warning.to_owned() },
            None => CodexResult::Installed { home },
        }))
    }

    fn install_claude(&self, home: &str) -> io::Result<()> {
        self.call("claude", format!("install claude {home}"))
    }

    fn install_opencode(&self, config: &str) -> io::Result<String> {
        self.call("opencode", format!("install opencode {config}")).map(|()| "1.2.3".to_owned())
    }

    fn install_agy(&self) -> io::Result<()> {
        self.call("agy", "install agy".to_owned())
    }

    fn install_pi(&self) -> io::Result<PiInstall> {
        self.call("pi", "install pi".to_owned())?;
        let mut state = self.state.borrow_mut();
        let is_changed = state["pi"]["extension"] != "current" && self.results["piUnchanged"] != true;
        if self.keeps_pi {
            state["pi"]["extension"] = json!("current");
        }
        Ok(PiInstall { directory: text(&state["pi"]["directory"]), is_changed, version: None })
    }

    fn uninstall_apps(&self, state: &BridgeState) -> io::Result<RemovedApps> {
        let homes: Vec<&str> = state.codex.iter().map(|codex| codex.home.as_str()).collect();
        let claude = state.claude.as_ref().map(|claude| &claude.home);
        let opencode = state.opencode.as_ref().map(|opencode| &opencode.config);
        self.call("apps", format!("uninstall {}", json!([homes, claude, opencode.is_some(), opencode])))?;
        let removed = |home: &&str| match self.results["skipped"][home].as_str() {
            Some(warning) => CodexResult::Skipped { home: (*home).to_owned(), warning: warning.to_owned() },
            None => CodexResult::Removed { home: (*home).to_owned(), history_kept: String::new() },
        };
        Ok(RemovedApps { codex: homes.iter().map(removed).collect(), has_opencode: opencode.is_some() })
    }

    fn uninstall_agy(&self) -> io::Result<()> {
        self.call("agyRemoval", "uninstall agy".to_owned())
    }

    fn uninstall_pi(&self) -> io::Result<()> {
        self.call("piRemoval", "uninstall pi".to_owned())?;
        if self.keeps_pi {
            self.state.borrow_mut()["pi"]["extension"] = json!("missing");
        }
        Ok(())
    }
}

pub struct Fake {
    /// The folder of everything; the home is `h` below it.
    pub folder: String,
    pub env: Env,
    pub platform: Platform,
    pub uid: Option<u32>,
    pub bridge: FakeBridge,
    /// The state of a made-up hook command; without one, the hook command is the real one.
    pub hooks: RefCell<Option<BTreeMap<&'static str, &'static str>>>,
    pub hook_calls: RefCell<Vec<String>>,
    pub runtime: Option<ServiceRuntime>,
    /// The enabled extensions of GNOME Shell; `None` cannot be read.
    pub extensions: Mutex<Option<Vec<String>>>,
    pub gnome_shell_major: f64,
    /// How often `gsettings` got a new list.
    pub panel_changes: Mutex<usize>,
    /// The stdout for each command line. Another line is a missing program.
    pub programs: BTreeMap<String, String>,
    pub program_calls: Mutex<Vec<String>>,
    pub ufw: String,
    pub reads: RefCell<Vec<String>>,
    pub report: Report,
    pub install_code: i32,
    /// `service` or `engine` for each install, and `doctor`.
    pub steps: RefCell<Vec<&'static str>>,
    pub out: RefCell<Vec<String>>,
    pub err: RefCell<Vec<String>>,
    pub prompts: RefCell<Vec<String>>,
}

pub fn no_apps() -> Value {
    json!({ "codex": [], "claude": { "detected": false }, "opencode": { "detected": false }, "agy": { "registered": false },
        "pi": { "detected": false, "extension": "missing", "directory": "/pi" } })
}

pub fn report(name: &str, family: &'static str, checks: Vec<Check>, advice: &[&str]) -> Report {
    Report {
        system: System { name: name.to_owned(), id: None, version_id: None, family: Some(family), mode: Mode::Normal },
        checks,
        board: BoardCheck { ok: true, versions: Default::default(), reason: String::new(), folder: None },
        commands: Commands::default(),
        advice: advice.iter().map(|line| (*line).to_owned()).collect(),
    }
}

pub const NODE_DETAIL: &str = "Node.js 24.0.0 (/usr/bin/node), built-in SQLite";

pub fn linux_report(status: &'static str) -> Report {
    let check = Check { id: "node", group: "Engine", status, detail: NODE_DETAIL.to_owned() };
    report("Test Linux", "debian", vec![check], &[])
}

impl Fake {
    /// `folder` is a temporary one. Each variable of a folder is below it.
    pub fn new(folder: &str) -> Self {
        let mut env = Env::default();
        for (name, place) in [
            ("HOME", "h"),
            ("USERPROFILE", "h"),
            ("XDG_CONFIG_HOME", "h/config"),
            ("XDG_DATA_HOME", "h/data"),
            ("XDG_STATE_HOME", "h/state"),
            ("XDG_CACHE_HOME", "h/cache"),
            ("XDG_RUNTIME_DIR", "h/run"),
            ("CLAUDE_CONFIG_DIR", "h/.claude"),
            ("PATH", "bin"),
        ] {
            env.insert(name.to_owned(), format!("{folder}/{place}"));
        }
        fs::create_dir_all(format!("{folder}/h/config/asb")).unwrap();
        Self {
            folder: folder.to_owned(),
            env,
            platform: Platform::Linux,
            uid: Some(1000),
            bridge: FakeBridge { state: RefCell::new(no_apps()), ..FakeBridge::default() },
            hooks: RefCell::default(),
            hook_calls: RefCell::default(),
            runtime: None,
            extensions: Mutex::new(Some(vec!["other".to_owned()])),
            gnome_shell_major: 0.0,
            panel_changes: Mutex::default(),
            programs: BTreeMap::new(),
            program_calls: Mutex::default(),
            ufw: String::new(),
            reads: RefCell::default(),
            report: linux_report("ok"),
            install_code: 0,
            steps: RefCell::default(),
            out: RefCell::default(),
            err: RefCell::default(),
            prompts: RefCell::default(),
        }
    }

    pub fn home(&self) -> String {
        format!("{}/h", self.folder)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        PathBuf::from(self.home()).join(name)
    }

    /// Writes `<config>/asb/<name>.json`.
    pub fn save(&self, name: &str, value: &Value) {
        fs::write(self.path(&format!("config/asb/{name}.json")), value.to_string()).unwrap();
    }

    /// Takes the running engine of the runtime record.
    pub fn use_engine_of(&mut self, env: &Env) {
        let runtime = read_service_runtime(env, Platform::Linux, &env["HOME"]);
        self.runtime = Some(runtime.unwrap());
    }

    fn fake_hook(&self, hook: Hook, args: &[String], setup: &HookSetup) -> io::Result<HookReply> {
        let Some(states) = &*self.hooks.borrow() else { return run_hook(hook, args, setup) };
        let name = match hook {
            Hook::Claude => "claude",
            Hook::Codex => "codex",
            Hook::Agy => "agy",
            Hook::Mcode => return run_hook(hook, args, setup),
        };
        if args[0] == "status" {
            return Ok(HookReply { code: 0, states: vec![states[name]] });
        }
        self.hook_calls.borrow_mut().push(format!("{name} {}", args[0]));
        let result = if args[0] == "install" { "installed" } else { "removed" };
        (setup.log)(&format!("{name}: {result}"));
        Ok(HookReply { code: 0, states: vec![result] })
    }

    pub fn with<T>(&self, work: impl FnOnce(FeatureContext<'_>) -> T) -> T {
        let home = self.home();
        // The runner is also for other threads, and the rest of the made-up system is for one.
        let (programs, calls) = (&self.programs, &self.program_calls);
        let (extensions, changes) = (&self.extensions, &self.panel_changes);
        let gnome_shell_major = self.gnome_shell_major;
        work(FeatureContext {
            env: &self.env,
            home: &home,
            platform: self.platform,
            uid: self.uid,
            root: ROOT,
            program: PROGRAM,
            run: &|program, args, _| {
                let missing = || RunError { code: Some("ENOENT".to_owned()), ..RunError::default() };
                let output = |stdout| Ok(RunOutput { stdout, ..RunOutput::default() });
                match (program, args) {
                    ("gnome-shell", _) => return output(format!("GNOME Shell {gnome_shell_major}.0")),
                    ("gsettings", ["get", ..]) => {
                        let list = extensions.lock().unwrap();
                        return output(format_string_list(list.as_deref().ok_or_else(missing)?));
                    }
                    ("gsettings", ["set", .., list]) => {
                        *changes.lock().unwrap() += 1;
                        *extensions.lock().unwrap() = parse_string_list(list);
                        return output(String::new());
                    }
                    _ => {}
                }
                let line = [&[program], args].concat().join(" ");
                let stdout = programs.get(&line).cloned();
                calls.lock().unwrap().push(line);
                output(stdout.ok_or_else(missing)?)
            },
            read: &|file| {
                self.reads.borrow_mut().push(file.to_owned());
                Ok(if file == "/etc/ufw/ufw.conf" { self.ufw.clone() } else { String::new() })
            },
            find: &|| Box::pin(async { self.runtime.clone() }),
            bridge: &self.bridge,
            run_hook: &|hook, args, setup| self.fake_hook(hook, args, setup),
            features_file: &format!("{home}/config/asb/features.json"),
            is_json: false,
            print: &|line| self.out.borrow_mut().push(line.to_owned()),
            print_error: &|line| self.err.borrow_mut().push(line.to_owned()),
        })
    }

    /// `asb features <args>`: the exit code.
    pub fn features(&self, args: &[&str]) -> i32 {
        self.with(|context| block_on(features::main(args, &context)))
    }

    /// `asb setup <args>`: the exit code.
    pub fn setup(&self, args: &[&str], input: &mut dyn Read) -> i32 {
        let install = |name: &'static str| -> asb::service::BoxFuture<'_, io::Result<i32>> {
            self.steps.borrow_mut().push(name);
            Box::pin(async { Ok(self.install_code) })
        };
        self.with(|features| {
            let options = SetupOptions {
                features,
                write: &|text| self.prompts.borrow_mut().push(text.to_owned()),
                doctor: &|| {
                    self.steps.borrow_mut().push("doctor");
                    Ok(self.report.clone())
                },
                install_service: &|| install("service"),
                install_engine: &|| install("engine"),
                start_limit: Duration::ZERO,
            };
            block_on(setup::main(args, &options, input))
        })
    }

    pub fn take_out(&self) -> Vec<String> {
        self.out.take()
    }

    /// Each path of the folder with its kind, mode, and content. The bytes that are no text count as their UTF-8 form.
    pub fn files(&self) -> BTreeMap<String, Value> {
        let mut files = BTreeMap::new();
        let mut waiting = vec![String::new()];
        while let Some(folder) = waiting.pop() {
            for name in read_dir_sorted(format!("{}/{folder}", self.folder)).unwrap() {
                let name = if folder.is_empty() { name } else { format!("{folder}/{name}") };
                let file = format!("{}/{name}", self.folder);
                let info = fs::symlink_metadata(&file).unwrap();
                let mode = info.permissions().mode() & 0o7777;
                let value = if info.is_symlink() {
                    json!({ "link": fs::read_link(&file).unwrap() })
                } else if info.is_dir() {
                    waiting.push(name.clone());
                    json!({ "folder": mode })
                } else {
                    json!({ "mode": mode, "text": String::from_utf8_lossy(&fs::read(&file).unwrap()) })
                };
                files.insert(name, value);
            }
        }
        files
    }
}

pub fn block_on<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    LocalSet::new().block_on(&runtime, work)
}

pub fn write_program(file: &str, body: &str) {
    fs::write(file, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}
