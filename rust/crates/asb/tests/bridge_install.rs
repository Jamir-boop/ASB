//! `test/asb-bridge.test.mjs`, `agy-bridge-install.test.mjs`, the installer tests of `bridge-windows.test.mjs`, `mcode-windows.test.mjs`, and
//! `pi-extension.test.mjs`, and the plugin files of `bridge/test/manifest.test.ts`.
//!
//! In other places: the tests of a fault while Claude registries are linked, and of a foreign owner (unit tests of `bridge_install/registry.rs`, which
//! let each file call fail), and the search on the Windows PATH (`asb-core`). The import of the built Pi extension stays a JavaScript test.
//!
//! Decided differences: an install needs no Bun, agy, mcode, and Pi start a private copy of `asb`, and only a Codex home whose plugin starts Bun gets the
//! warning about it.
#![cfg(unix)]

#[cfg(target_os = "linux")]
#[path = "bridge_install/migrate.rs"]
mod migrate;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, symlink};
use std::path::Path;
use std::process::Command;

use asb::bridge_install::{
    BridgeOptions, CommandLine, OpencodePaths, SkillState, codex_bun_on_path, command_line, has_old_plugin,
    installed_copy_starts_bun, link_claude_registry, main, opencode_paths, parse_debug_paths, pi_doctor, skill_state,
};
use asb_core::folder::{read_dir_entries, read_dir_sorted};
use asb_core::hook_install::HookAction;
use asb_core::hook_install::agy::agy_hook_entry;
use asb_core::hook_install::mcode::change_mcode_hook;
use asb_core::js;
use asb_core::machine_update::sha256_hex;
use asb_core::opencode::rows::default_open_code_state_dir;
use asb_core::package_files::installed_programs;
use asb_core::platform::{Env, Platform};
use serde_json::{Value, json};
use tempfile::TempDir;

const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const CODEX_STEP: &str = "Next: open Codex, go to Plugins > ASB Bridge, and trust both hooks. Then restart Codex.";
const OPENCODE_STEP: &str =
    "OpenCode loads the plugin by itself. A session shows to other agents after it runs a turn.";
const GUIDE_STEP: &str = "Use $bridge in Codex and /bridge in Claude Code when you want the usage guide.";
const UPGRADE_STEP: &str = "After an ASB upgrade, run the install command again with the same targets.";
/// The MCP file of the Codex plugin of 1.x.
const OLD_MCP: &str = r#"{"mcpServers":{"asb_bridge":{"command":"bun","args":["./dist/server.js"]}}}"#;
/// The answer of `codex plugin add`, for a stand-in.
const FAIL_FOR_HOME: &str = r#"if [ "$CODEX_HOME" = "$BRIDGE_FAIL_HOME" ] && [ "$*" = "$BRIDGE_FAIL_CALL" ]; then printf '%s\n' "$BRIDGE_FAIL_REASON" >&2; exit 1; fi
"#;

type Tree = BTreeMap<String, String>;

fn repository(file: &str) -> Vec<u8> {
    fs::read(format!("{REPOSITORY}/{file}")).unwrap()
}

fn repository_json(file: &str) -> Value {
    serde_json::from_slice(&repository(file)).unwrap()
}

fn version() -> String {
    repository_json("bridge/package.json")["version"].as_str().unwrap().to_owned()
}

fn write(file: impl AsRef<Path>, bytes: impl AsRef<[u8]>) {
    write_with_mode(file, bytes, 0o644);
}

fn write_with_mode(file: impl AsRef<Path>, bytes: impl AsRef<[u8]>, mode: u32) {
    let file = file.as_ref();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let _ = fs::remove_file(file);
    let mut handle = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(file).unwrap();
    std::io::Write::write_all(&mut handle, bytes.as_ref()).unwrap();
    chmod(file, mode);
}

fn chmod(file: impl AsRef<Path>, mode: u32) {
    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode_of(file: impl AsRef<Path>) -> u32 {
    fs::symlink_metadata(file).unwrap().mode() & 0o777
}

fn read(file: impl AsRef<Path>) -> String {
    fs::read_to_string(file).unwrap()
}

fn read_json(file: impl AsRef<Path>) -> Value {
    serde_json::from_str(&read(file)).unwrap()
}

fn copy_tree(from: &str, to: &str) {
    fs::create_dir_all(to).unwrap();
    for entry in read_dir_entries(from).unwrap() {
        let [from, to] = [from, to].map(|folder| format!("{folder}/{}", entry.name));
        if entry.file_type.is_dir() { copy_tree(&from, &to) } else { fs::copy(from, to).map(drop).unwrap() }
    }
}

/// The package as an install has it: the files of the repository, and a made-up `asb`.
fn make_package(root: &str) {
    copy_tree(&format!("{REPOSITORY}/bridge/agent-skills"), &format!("{root}/bridge/agent-skills"));
    for file in [
        ".agents/plugins/marketplace.json",
        "bridge/.codex-plugin/plugin.json",
        "bridge/.mcp.json",
        "bridge/hooks/hooks.json",
        "bridge/dist/opencode.js",
        "bridge/dist/agy.js",
        "bridge/dist/mcode.js",
        "bridge/dist/pi.js",
        "bridge/dist/pi-host.js",
        "scripts/asb-console-input.ps1",
    ] {
        write(format!("{root}/{file}"), repository(file));
    }
    for program in ["bin/asb", "bridge/bin/asb"] {
        write_with_mode(format!("{root}/{program}"), "made-up asb\n", 0o755);
    }
}

fn snapshot(folder: &str) -> Tree {
    let mut tree = Tree::new();
    let mut waiting = vec![String::new()];
    while let Some(prefix) = waiting.pop() {
        for entry in read_dir_entries(format!("{folder}/{prefix}")).unwrap() {
            let name = format!("{prefix}{}", entry.name);
            let file = format!("{folder}/{name}");
            let content = if entry.file_type.is_dir() {
                waiting.push(format!("{name}/"));
                "directory".to_owned()
            } else if entry.file_type.is_symlink() {
                format!("link {}", fs::read_link(file).unwrap().display())
            } else {
                String::from_utf8_lossy(&fs::read(file).unwrap()).into_owned()
            };
            tree.insert(name, content);
        }
    }
    tree
}

fn without(mut tree: Tree, parts: &[&str]) -> Tree {
    tree.retain(|file, _| !parts.iter().any(|part| file.contains(part)));
    tree
}

struct Output {
    code: i32,
    out: String,
    err: String,
}

impl Output {
    #[track_caller]
    fn passed(self) -> Self {
        assert_eq!(self.code, 0, "{}{}", self.out, self.err);
        self
    }

    #[track_caller]
    fn refused(self, text: &str) -> Self {
        assert_eq!(self.code, 1, "{}", self.out);
        assert!(self.err.contains(text), "{}", self.err);
        self
    }

    fn json(&self) -> Value {
        js::parse(&self.out).unwrap()
    }
}

/// A made-up user with Codex, Claude Code, and Bun.
struct Fixture {
    temporary: TempDir,
    home: String,
    bin: String,
    codex: String,
    personal: String,
    claude: String,
    opencode: String,
    root: String,
    env: Env,
    platform: Platform,
}

impl Fixture {
    fn new() -> Self {
        rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
        let temporary = tempfile::tempdir().unwrap();
        let folder = temporary.path().to_str().unwrap().to_owned();
        let at = |name: &str| format!("{folder}/{name}");
        let home = at("home");
        for name in ["bin", "proc", "home/.codex", "home/.codex-personal", "home/.codex-other", "home/.claude"] {
            fs::create_dir_all(at(name)).unwrap();
        }
        for name in ["home/.codex/config.toml", "home/.codex-personal/config.toml"] {
            write(at(name), "# Synthetic config\n");
        }
        make_package(&at("package"));
        let env = [
            ("HOME", home.clone()),
            ("CLAUDE_CONFIG_DIR", at("home/.claude")),
            ("CODEX_HOME", at("home/.codex")),
            ("XDG_CONFIG_HOME", at("home/.config")),
            ("XDG_STATE_HOME", at("home/.local/state")),
            ("XDG_DATA_HOME", at("home/.local/share")),
            ("XDG_CACHE_HOME", at("home/.cache")),
            ("XDG_RUNTIME_DIR", at("run")),
            ("PATH", format!("{}:/usr/bin:/bin", at("bin"))),
            ("BRIDGE_LOG", at("calls.log")),
        ];
        let fixture = Self {
            home,
            bin: at("bin"),
            codex: at("home/.codex"),
            personal: at("home/.codex-personal"),
            claude: at("home/.claude"),
            opencode: at("home/.config/opencode"),
            root: at("package"),
            env: env.map(|(name, value)| (name.to_owned(), value)).into_iter().collect(),
            platform: Platform::Linux,
            temporary,
        };
        for name in ["codex", "bun", "claude"] {
            fixture.program(name, "if [ \"${1-}\" = --version ]; then printf '%s\\n' \"${0##*/} 2.1.224\"; fi\n");
        }
        fixture
    }

    fn at(&self, name: &str) -> String {
        format!("{}/{name}", self.temporary.path().to_str().unwrap())
    }

    /// A stand-in on PATH that logs its calls.
    fn program(&self, name: &str, body: &str) {
        let log = "#!/bin/sh\nprintf '%s|%s|%s\\n' \"${0##*/}\" \"${CODEX_HOME-}\" \"$*\" >> \"$BRIDGE_LOG\"\n";
        write_with_mode(format!("{}/{name}", self.bin), format!("{log}{body}"), 0o755);
    }

    fn opencode_program(&self) {
        let state = self.at("home/.local/state/opencode");
        let paths = format!("printf 'config: %s\\nstate: %s\\n' '{}' '{state}'", self.opencode);
        self.program(
            "opencode",
            &format!("if [ \"${{1-}}\" = debug ]; then {paths}; exit 0; fi\nprintf 'opencode 2.1.2\\n'\n"),
        );
    }

    fn with<T>(&self, work: impl FnOnce(&BridgeOptions) -> T) -> T {
        let (program, proc_root) = (format!("{}/bin/asb", self.root), self.at("proc"));
        work(&BridgeOptions {
            platform: self.platform,
            os_home: Some(&self.env["HOME"]),
            source_root: Some(&self.root),
            program: Some(&program),
            proc_root: &proc_root,
            ..BridgeOptions::new(&self.env)
        })
    }

    fn run(&self, args: &[&str]) -> Output {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        self.output("ASB Bridge failed", |options| main(&args, options))
    }

    /// What a command prints, and its exit code. `failed` comes before the text of its error.
    fn output(&self, failed: &str, command: impl FnOnce(&BridgeOptions) -> std::io::Result<i32>) -> Output {
        let (out, err) = (RefCell::new(String::new()), RefCell::new(String::new()));
        let line = |text: &str, to: &RefCell<String>| *to.borrow_mut() += &format!("{text}\n");
        let (print, print_error) = (|text: &str| line(text, &out), |text: &str| line(text, &err));
        let code = self.with(|options| {
            let options = BridgeOptions { print: &print, print_error: &print_error, ..options.clone() };
            command(&options).unwrap_or_else(|error| {
                print_error(&format!("{failed}: {error}"));
                1
            })
        });
        Output { code, out: out.take(), err: err.take() }
    }

    fn report(&self) -> Value {
        self.run(&["status", "--json"]).passed().json()
    }

    fn codex_report(&self, home: &str) -> Value {
        let report = self.report();
        report["codex"].as_array().unwrap().iter().find(|item| item["home"] == home).unwrap().clone()
    }

    /// The calls since the last look.
    fn calls(&self) -> Vec<String> {
        let log = self.at("calls.log");
        let calls = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(log);
        calls.lines().map(str::to_owned).collect()
    }

    fn install_calls(&self, home: &str) -> [String; 2] {
        [
            format!("codex|{home}|plugin marketplace add {}", self.root),
            format!("codex|{home}|plugin add asb-bridge@asb"),
        ]
    }

    fn process(&self, pid: u32, variables: &[(&str, &str)], args: &[&str]) -> String {
        let folder = self.at(&format!("proc/{pid}"));
        let environ: String = variables.iter().map(|(name, value)| format!("{name}={value}\0")).collect();
        write(format!("{folder}/cmdline"), format!("{}\0", args.join("\0")));
        write(format!("{folder}/environ"), environ);
        folder
    }

    fn app_server(&self, pid: u32, variables: &[(&str, &str)]) -> String {
        self.process(pid, variables, &["/usr/bin/codex", "app-server"])
    }

    /// The Codex plugin of 1.x in this home, as Codex keeps it.
    fn old_plugin(&self, home: &str) {
        write(format!("{home}/config.toml"), "[plugins.\"asb-bridge@asb\"]\nenabled = true\n");
        write(format!("{home}/plugins/cache/asb/asb-bridge/0.15.8/.mcp.json"), OLD_MCP);
    }

    fn bun_on_path(&self) -> Option<bool> {
        self.with(|options| codex_bun_on_path(&self.codex, options)).unwrap()
    }

    fn copies(&self) -> Vec<String> {
        let mut names = read_dir_sorted(self.at("home/.local/share/asb-bridge/bin")).unwrap_or_default();
        names.retain(|name| name != "entries.json");
        names
    }

    /// The real program in the folder of a made-up package, as an install has it.
    fn real_program(&self) -> String {
        let program = format!("{}/bin/asb", self.root);
        fs::remove_file(&program).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_asb"), &program).unwrap();
        program
    }

    fn run_program(&self, program: &str, args: &[&str]) -> Output {
        let mut command = Command::new(program);
        command.args(args).env_clear().envs(&self.env).stdin(std::process::Stdio::null());
        let output = loop {
            match command.output() {
                // A process that another test starts holds the new copy open for writing until its own program runs.
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => std::thread::yield_now(),
                output => break output.unwrap(),
            }
        };
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        Output { code: output.status.code().unwrap(), out: text(output.stdout), err: text(output.stderr) }
    }

    fn copy(&self) -> String {
        let hash = &sha256_hex(b"made-up asb\n")[..12];
        self.at(&format!("home/.local/share/asb-bridge/bin/{}-{hash}/asb", version()))
    }
}

/// An intact skill of another ASB build.
fn make_outdated(directory: &str) {
    let text = format!("{}x", read(format!("{directory}/SKILL.md")));
    write(format!("{directory}/SKILL.md"), &text);
    let mut record = read_json(format!("{directory}/.asb-bridge.json"));
    record["files"]["SKILL.md"] = sha256_hex(text.as_bytes()).into();
    write(format!("{directory}/.asb-bridge.json"), record.to_string());
}

#[track_caller]
fn assert_owned(directory: &str, provider: &str) {
    let record = read_json(format!("{directory}/.asb-bridge.json"));
    assert_eq!(record["owner"], "asb-bridge");
    let expected: &[&str] = if provider == "codex" { &["SKILL.md", "agents/openai.yaml"] } else { &["SKILL.md"] };
    assert_eq!(record["files"].as_object().unwrap().keys().collect::<Vec<_>>(), expected);
    for file in expected {
        let bytes = fs::read(format!("{directory}/{file}")).unwrap();
        assert_eq!(record["files"][*file], sha256_hex(&bytes));
        assert_eq!(bytes, repository(&format!("bridge/agent-skills/{provider}/bridge/{file}")));
    }
    assert_eq!(mode_of(format!("{directory}/.asb-bridge.json")), 0o600);
    assert_eq!(skill_state(directory).unwrap(), SkillState::Ok);
}

fn status_distinguishes_skills(provider: &str) {
    let f = Fixture::new();
    let home = match provider {
        "claude" => &f.claude,
        "codex" => &f.personal,
        _ => &f.opencode,
    };
    let flag = format!("--{provider}");
    let args = if provider == "codex" { vec!["--codex-home", home] } else { vec![&*flag] };
    let install = [&["install"], &args[..]].concat();
    let directory = format!("{home}/skills/bridge");
    let skill = || {
        let report = if provider == "codex" { f.codex_report(home) } else { f.report()[provider].clone() };
        json!([report["skill"], report["skillCurrent"]])
    };
    let line = |text: &str| {
        let out = f.run(&["status"]).passed().out;
        assert!(out.lines().any(|line| line.contains(&**home) && line.contains(text)), "{out}");
    };
    assert_eq!(skill(), json!(["missing", null]));
    f.run(&install).passed();
    assert_eq!(skill(), json!(["ok", true]));
    line("skill ok (current)");
    make_outdated(&directory);
    assert_eq!(skill(), json!(["ok", false]));
    line(&format!("skill ok (out of date: run asb bridge install {})", args.join(" ")));
    write(format!("{directory}/SKILL.md"), "User edit\n");
    assert_eq!(skill(), json!(["modified", null]));
    line("skill modified;");
}

#[test]
fn bridge_status_distinguishes_current_and_out_of_date_claude_skills() {
    status_distinguishes_skills("claude");
}

#[test]
fn bridge_status_distinguishes_current_and_out_of_date_codex_skills() {
    status_distinguishes_skills("codex");
}

#[test]
fn bridge_status_distinguishes_current_and_out_of_date_opencode_skills() {
    status_distinguishes_skills("opencode");
}

#[test]
fn bridge_install_updates_an_out_of_date_claude_skill_without_force() {
    let f = Fixture::new();
    f.run(&["install", "--claude"]).passed();
    make_outdated(&format!("{}/skills/bridge", f.claude));
    assert_eq!(f.report()["claude"]["skillCurrent"], false);
    f.run(&["install", "--claude"]).passed();
    assert_eq!(f.report()["claude"]["skillCurrent"], true);
    assert_owned(&format!("{}/skills/bridge", f.claude), "claude");
}

/// The library of Node.js names the folder that it tried, with its random letters.
#[test]
fn a_folder_that_takes_no_staging_folder_gives_an_error_with_the_name_of_that_folder() {
    // Root can write to each folder.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let f = Fixture::new();
    let plugins = format!("{}/plugins", f.opencode);
    fs::create_dir_all(&plugins).unwrap();
    chmod(&plugins, 0o555);
    let result = f.run(&["install", "--opencode", "--opencode-config", &f.opencode]);
    chmod(&plugins, 0o755);
    assert_eq!(result.code, 1);
    let start = format!("EACCES: permission denied, mkdtemp '{plugins}/.asb-bridge-stage-");
    let (_, rest) = result.err.split_once(&start).unwrap_or_else(|| panic!("{}", result.err));
    let name = rest.split('\'').next().unwrap();
    assert!(name.len() == 6 && name != "XXXXXX" && name.bytes().all(|byte| byte.is_ascii_alphanumeric()), "{name}");
}

#[test]
fn bridge_mutations_without_targets_show_detected_targets_and_usage_without_calls_or_writes() {
    let f = Fixture::new();
    let before = snapshot(&f.home);
    for args in [&["install"][..], &["uninstall"], &["install", "--force"]] {
        let out = f.run(args).passed().out;
        for text in ["Use: asb bridge", &f.codex, &f.personal, &f.claude] {
            assert!(out.contains(text), "{out}");
        }
        assert!(!out.contains(".codex-other"));
        assert!(f.calls().is_empty());
        assert_eq!(snapshot(&f.home), before);
    }
}

#[test]
fn bridge_installs_explicit_codex_and_claude_skills_through_the_selected_codex_home() {
    let f = Fixture::new();
    let result = f.run(&["install", "--codex-home", &f.personal, "--claude"]).passed();
    assert_eq!(f.calls(), f.install_calls(&f.personal));
    assert_owned(&format!("{}/skills/bridge", f.personal), "codex");
    assert_owned(&format!("{}/skills/bridge", f.claude), "claude");
    assert!(!Path::new(&f.codex).join("skills").exists());
    let lines = format!(
        "Codex {}: installed\nClaude {}: installed\n{CODEX_STEP}\n{GUIDE_STEP}\n{UPGRADE_STEP}\n",
        f.personal, f.claude
    );
    assert_eq!(result.out, lines);
}

#[test]
fn bridge_install_prints_only_the_next_steps_of_what_it_installed() {
    let mut f = Fixture::new();
    let out = f.run(&["install", "--opencode", "--opencode-config", &f.opencode]).passed().out;
    assert_eq!(out, format!("OpenCode {}: installed {}\n{OPENCODE_STEP}\n{UPGRADE_STEP}\n", f.opencode, version()));
    let out = f.run(&["install", "--codex-home", &f.codex]).passed().out;
    let guide = "Use $bridge in Codex when you want the usage guide.";
    assert_eq!(out, format!("Codex {}: installed\n{CODEX_STEP}\n{guide}\n{UPGRADE_STEP}\n", f.codex));
    let out = f.run(&["install", "--claude"]).passed().out;
    let guide = "Use /bridge in Claude Code when you want the usage guide.";
    assert_eq!(out, format!("Claude {}: installed\n{guide}\n{UPGRADE_STEP}\n", f.claude));
    // The only Codex home is skipped: no Codex step.
    f.program("codex", FAIL_FOR_HOME);
    f.env.insert("BRIDGE_FAIL_HOME".into(), f.personal.clone());
    f.env.insert("BRIDGE_FAIL_CALL".into(), "plugin add asb-bridge@asb".into());
    let skipped = f.run(&["install", "--codex-home", &f.personal]);
    assert_eq!((skipped.code, skipped.out), (1, format!("{UPGRADE_STEP}\n")));
}

const DENIED: &str = "Error: Access is denied. (os error 5)";
const IN_USE: &str =
    "Error: The process cannot access the file because it is being used by another process. (os error 32)";
/// The system, the reason that codex gives, and whether ASB adds its hint about Windows.
const CODEX_FAILURES: [(Platform, &str, bool); 4] = [
    (Platform::Windows, DENIED, true),
    (Platform::Linux, DENIED, false),
    (Platform::Windows, "Error: something else", false),
    (Platform::Windows, IN_USE, true),
];

fn hint(is_shown: bool, command: &str) -> String {
    let text = " On Windows, a running Codex keeps the plugin folder in use: close Codex, then run asb bridge";
    if is_shown { format!("{text} {command} again.") } else { String::new() }
}

fn failing_fixture(platform: Platform, reason: &str, call: &str) -> Fixture {
    let mut f = Fixture::new();
    f.platform = platform;
    f.program("codex", FAIL_FOR_HOME);
    for (name, value) in [
        ("BRIDGE_FAIL_HOME", f.personal.clone()),
        ("BRIDGE_FAIL_CALL", call.into()),
        ("BRIDGE_FAIL_REASON", reason.into()),
    ] {
        f.env.insert(name.into(), value);
    }
    f
}

#[test]
fn bridge_install_continues_after_a_codex_command_failure() {
    for (platform, reason, has_hint) in CODEX_FAILURES {
        let f = failing_fixture(platform, reason, "plugin add asb-bridge@asb");
        let homes = ["--codex-home", &f.personal, "--codex-home", &f.codex];
        let others = ["--claude", "--opencode", "--opencode-config", &f.opencode];
        let result = f.run(&[&["install"], &homes[..], &others].concat());
        assert_eq!(result.code, 1);
        let warning = format!("codex plugin add asb-bridge@asb failed. {reason}{}", hint(has_hint, "install"));
        assert_eq!(result.err, format!("Warning: {}: {warning}\n", f.personal));
        for line in [
            format!("Codex {}: installed\n", f.codex),
            format!("Claude {}: installed\n", f.claude),
            format!("OpenCode {}: installed ", f.opencode),
        ] {
            assert!(result.out.contains(&line), "{}", result.out);
        }
        // One Codex home is installed, so the Codex step stays.
        assert!(result.out.ends_with(&format!("{CODEX_STEP}\n{OPENCODE_STEP}\n{GUIDE_STEP}\n{UPGRADE_STEP}\n")));
        assert_owned(&format!("{}/skills/bridge", f.codex), "codex");
        assert_owned(&format!("{}/skills/bridge", f.claude), "claude");
        assert_owned(&format!("{}/skills/bridge", f.opencode), "opencode");
        assert_eq!(skill_state(&format!("{}/plugins/asb-bridge", f.opencode)).unwrap(), SkillState::Ok);
        assert!(!Path::new(&f.personal).join("skills/bridge").exists());
        assert_eq!(f.calls(), [f.install_calls(&f.personal), f.install_calls(&f.codex)].concat());
    }
}

#[test]
fn bridge_uninstall_continues_after_a_codex_command_failure() {
    for (platform, reason, has_hint) in CODEX_FAILURES {
        let f = failing_fixture(platform, reason, "plugin remove asb-bridge@asb");
        let homes = ["--codex-home", &f.personal, "--codex-home", &f.codex];
        let targets = [&homes[..], &["--claude", "--opencode", "--opencode-config", &f.opencode]].concat();
        f.run(&[&["install"], &targets[..]].concat()).passed();
        f.calls();
        let result = f.run(&[&["uninstall"], &targets[..]].concat());
        assert_eq!(result.code, 1);
        let warning = format!("codex plugin remove asb-bridge@asb failed. {reason}{}", hint(has_hint, "uninstall"));
        assert_eq!(result.err, format!("Warning: {}: {warning}\n", f.personal));
        let state = f.at("home/.local/state/opencode/plugin-state/asb-bridge");
        for line in [
            format!("Codex {0}: removed; message history stays at {0}/plugin-state/asb-bridge\n", f.codex),
            format!("Claude {}: removed\n", f.claude),
            format!(
                "OpenCode {}: removed; message history stays at {state}\nRestart OpenCode to unload the ASB Bridge plugin.\n",
                f.opencode
            ),
        ] {
            assert!(result.out.contains(&line), "{}", result.out);
        }
        assert_owned(&format!("{}/skills/bridge", f.personal), "codex");
        for directory in [&f.codex, &f.claude, &f.opencode] {
            assert!(!Path::new(directory).join("skills/bridge").exists());
        }
        assert!(!Path::new(&f.opencode).join("plugins/asb-bridge").exists());
        let codex = |home: &str, call: &str| format!("codex|{home}|plugin {call}");
        assert_eq!(
            f.calls(),
            [
                codex(&f.personal, "remove asb-bridge@asb"),
                codex(&f.codex, "remove asb-bridge@asb"),
                codex(&f.codex, "marketplace remove asb"),
            ]
        );
    }
}

#[test]
fn codex_failures_show_only_the_last_nonempty_stderr_line_capped_at_200_characters() {
    let mut f = Fixture::new();
    let file = f.at("stderr.txt");
    f.program("codex", "cat \"$BRIDGE_STDERR\" >&2\nexit 1\n");
    f.env.insert("BRIDGE_STDERR".into(), file.clone());
    f.env.insert("BRIDGE_PRIVATE_VALUE".into(), "synthetic-private-value".into());
    let before = snapshot(&f.home);
    for (output, reason) in [
        ("first diagnostic\n\n  final reason  \r\n \t\n".to_owned(), " final reason".to_owned()),
        (format!("previous line\n{}\n", "x".repeat(250)), format!(" {}", "x".repeat(200))),
        (String::new(), String::new()),
    ] {
        write(&file, output);
        let result = f.run(&["install", "--codex-home", &f.codex]);
        assert_eq!(result.code, 1);
        assert_eq!(result.err, format!("Warning: {}: codex plugin marketplace add failed.{reason}\n", f.codex));
        assert_eq!(f.calls(), [format!("codex|{}|plugin marketplace add {}", f.codex, f.root)]);
        assert_eq!(snapshot(&f.home), before);
    }
}

#[test]
fn bridge_install_is_repeatable_and_replaces_only_a_changed_marketplace_source() {
    let f = Fixture::new();
    let config = format!("{}/config.toml", f.codex);
    write(&config, "[marketplaces.asb]\nsource_type = \"local\"\nsource = \"/old/asb\"\n");
    f.run(&["install", "--codex-home", &f.codex, "--claude"]).passed();
    let first = snapshot(&f.home);
    f.run(&["install", "--codex-home", &f.codex, "--claude"]).passed();
    assert_eq!(snapshot(&f.home), first);
    assert_eq!(f.calls().iter().filter(|line| line.ends_with("plugin marketplace remove asb")).count(), 2);
    write(&config, format!("[marketplaces.asb]\nsource_type = \"local\"\nsource = {}\n", json!(f.root)));
    f.run(&["install", "--codex-home", &f.codex]).passed();
    assert_eq!(f.calls(), f.install_calls(&f.codex));
}

#[test]
fn foreign_bridge_skills_refuse_before_plugin_changes_and_force_replaces_the_intended_tree() {
    let f = Fixture::new();
    let directory = format!("{}/skills/bridge", f.codex);
    write(format!("{directory}/SKILL.md"), "User skill\n");
    write(format!("{directory}/extra.txt"), "User file\n");
    let before = snapshot(&f.home);
    f.run(&["install", "--codex-home", &f.codex]).refused("foreign bridge skill");
    assert_eq!(snapshot(&f.home), before);
    assert!(f.calls().is_empty());
    f.run(&["install", "--codex-home", &f.codex, "--force"]).passed();
    assert_owned(&directory, "codex");
    assert!(!Path::new(&directory).join("extra.txt").exists());
}

#[test]
fn old_plugin_homes_are_skipped_with_the_migration_warning_without_plugin_or_skill_writes() {
    let f = Fixture::new();
    write(format!("{}/config.toml", f.codex), "[plugins.\"claude-uds-bridge@leonkohli\"]\nenabled = true\n");
    let before = snapshot(&f.home);
    f.run(&["install", "--codex-home", &f.codex]).refused(
        "the old claude-uds-bridge plugin is installed here; run bridge/scripts/migrate-from-claude-uds-bridge.mjs first",
    );
    assert!(f.calls().is_empty());
    assert_eq!(snapshot(&f.home), before);
}

#[test]
fn retained_old_hook_trust_permits_install_and_does_not_report_the_old_plugin() {
    let f = Fixture::new();
    let trust = |event: &str| {
        format!("[hooks.state.\"claude-uds-bridge@leonkohli:hooks/hooks.json:{event}:0:0\"]\ntrusted = true\n")
    };
    let config = trust("session_start") + &trust("session_end");
    write(format!("{}/config.toml", f.codex), &config);
    assert!(!has_old_plugin(&config));
    f.run(&["install", "--codex-home", &f.codex]).passed();
    assert_eq!(f.calls(), f.install_calls(&f.codex));
    assert_owned(&format!("{}/skills/bridge", f.codex), "codex");
    let before = snapshot(&f.home);
    let report = f.codex_report(&f.codex);
    assert_eq!((&report["oldPlugin"], &report["warning"]), (&json!(false), &Value::Null));
    assert_eq!(snapshot(&f.home), before);
    assert_eq!(read(format!("{}/config.toml", f.codex)), config);
    assert!(f.calls().iter().all(|line| line.ends_with("|--version")));
}

/// 1.26.0 refused a Codex install without Bun. The plugin of 2.0.0 starts `asb`.
#[test]
fn missing_bun_stops_no_install() {
    let mut f = Fixture::new();
    fs::remove_file(format!("{}/bun", f.bin)).unwrap();
    f.env.insert("PATH".into(), f.bin.clone());
    f.run(&["install", "--codex-home", &f.codex, "--claude", "--pi"]).passed();
    assert_eq!(f.calls(), f.install_calls(&f.codex));
    assert_owned(&format!("{}/skills/bridge", f.claude), "claude");
    let report = f.report();
    assert_eq!((&report["versions"]["bun"], &report["pi"]["bun"]), (&Value::Null, &json!(true)));
}

#[test]
fn bridge_uninstall_works_without_bun_and_still_requires_codex() {
    let mut f = Fixture::new();
    f.run(&["install", "--codex-home", &f.codex]).passed();
    fs::remove_file(format!("{}/bun", f.bin)).unwrap();
    f.calls();
    f.env.insert("PATH".into(), f.bin.clone());
    f.run(&["uninstall", "--codex-home", &f.codex]).passed();
    let codex = |call: &str| format!("codex|{}|plugin {call}", f.codex);
    assert_eq!(f.calls(), [codex("remove asb-bridge@asb"), codex("marketplace remove asb")]);
    assert!(!Path::new(&f.codex).join("skills/bridge").exists());
    fs::remove_file(format!("{}/codex", f.bin)).unwrap();
    let before = snapshot(&f.home);
    f.run(&["uninstall", "--codex-home", &f.codex]).refused("needs codex on PATH");
    assert!(f.calls().is_empty());
    assert_eq!(snapshot(&f.home), before);
}

#[test]
fn bridge_uninstall_removes_owned_skills_and_retains_message_history_and_foreign_skills() {
    let f = Fixture::new();
    f.run(&["install", "--codex-home", &f.codex, "--claude"]).passed();
    let history = format!("{}/plugin-state/asb-bridge/history.sqlite", f.codex);
    write(&history, "Synthetic history\n");
    f.calls();
    let result = f.run(&["uninstall", "--codex-home", &f.codex, "--claude"]).passed();
    let codex = |call: &str| format!("codex|{}|plugin {call}", f.codex);
    assert_eq!(f.calls(), [codex("remove asb-bridge@asb"), codex("marketplace remove asb")]);
    for home in [&f.codex, &f.claude] {
        assert!(!Path::new(home).join("skills/bridge").exists());
    }
    assert_eq!(read(history), "Synthetic history\n");
    assert!(result.out.contains("message history stays"));
    write(format!("{}/skills/bridge/SKILL.md", f.personal), "Foreign skill\n");
    let before = snapshot(&f.home);
    f.run(&["uninstall", "--codex-home", &f.personal]).refused("foreign");
    assert!(f.calls().is_empty());
    assert_eq!(snapshot(&f.home), before);
    f.run(&["uninstall", "--codex-home", &f.personal, "--force"]).passed();
    assert!(!Path::new(&f.personal).join("skills/bridge").exists());
}

#[test]
fn bridge_status_reports_configuration_version_trust_skill_ownership_and_live_receivers_read_only() {
    let f = Fixture::new();
    let version = version();
    f.run(&["install", "--codex-home", &f.codex, "--claude"]).passed();
    fs::create_dir_all(format!("{}/plugins/cache/asb/asb-bridge/{version}", f.codex)).unwrap();
    write(format!("{}/plugin-state/asb-bridge/task.sqlite", f.codex), "Synthetic state\n");
    let trust = |event: &str| format!("[hooks.state.\"asb-bridge@asb:hooks/hooks.json:{event}:0:0\"]\n");
    let plugin = "[plugins.\"asb-bridge@asb\"]\nenabled = true\n";
    let source = format!("[marketplaces.asb]\nsource_type = \"local\"\nsource = {}\n", json!(f.root));
    write(format!("{}/config.toml", f.codex), source + plugin + &trust("session_start") + &trust("session_end"));
    write(format!("{}/config.toml", f.personal), "[plugins.\"claude-uds-bridge@leonkohli\"]\nenabled = true\n");
    let own = std::process::id();
    for (name, row) in [
        ("live", json!({ "entrypoint": "codex-asb-bridge", "pid": own }).to_string()),
        ("unrelated", json!({ "entrypoint": "other", "pid": own }).to_string()),
        ("stale", json!({ "entrypoint": "codex-asb-bridge", "pid": i32::MAX }).to_string()),
        ("invalid", json!({ "entrypoint": "codex-asb-bridge", "pid": -1 }).to_string()),
        ("broken", "{".into()),
    ] {
        write(format!("{}/sessions/{name}.json", f.claude), row);
    }
    f.calls();
    let before = snapshot(&f.home);
    let report = f.report();
    assert!(f.calls().iter().all(|line| line.ends_with("|--version")));
    let codex = f.codex_report(&f.codex);
    assert_eq!(codex["marketplace"], json!({ "installed": true, "source": f.root }));
    let plugin = json!({ "installed": true, "enabled": true, "versions": [version], "version": version,
        "expectedVersion": version, "versionMatches": true });
    assert_eq!(codex["plugin"], plugin);
    assert_eq!(codex["hooks"], json!({ "session_start": true, "session_end": true }));
    assert_eq!((&codex["skill"], &codex["stateFiles"]), (&json!("ok"), &json!(1)));
    let personal = f.codex_report(&f.personal);
    assert_eq!(personal["oldPlugin"], true);
    assert!(personal["warning"].as_str().unwrap().contains("migrate-from-claude-uds-bridge"));
    assert_eq!((&report["claude"]["skill"], &report["claude"]["version"]), (&json!("ok"), &json!("claude 2.1.224")));
    assert!(report["claude"]["requirement"].as_str().unwrap().contains("2.1.224"));
    assert_eq!(report["liveReceivers"], 1);
    assert_eq!(report["versions"], json!({ "bun": "bun 2.1.224", "codex": "codex 2.1.224", "opencode": null }));
    let opencode = &report["opencode"];
    assert_eq!((&opencode["plugin"], &opencode["expectedVersion"]), (&json!("missing"), &json!(version)));
    assert_eq!((&opencode["versionMatches"], &opencode["liveReceivers"]), (&json!(false), &json!(0)));
    assert_eq!(snapshot(&f.home), before);
}

#[test]
fn bridge_status_reports_bun_on_each_app_server_path_as_true_false_or_null() {
    let f = Fixture::new();
    let (other, without_bun) = (f.at("home/.codex-other"), f.at("desktop-bin"));
    fs::create_dir_all(format!("{without_bun}/bun")).unwrap();
    for home in [&f.codex, &other, &f.personal] {
        f.old_plugin(home);
    }
    let variables = [("HOME", &*f.home), ("PATH", &f.bin), ("SYNTHETIC_SECRET", "never-print-this")];
    f.process(101, &variables, &["/usr/bin/codex", "--trace", "app-server"]);
    f.app_server(102, &[("HOME", "/synthetic/other-home"), ("CODEX_HOME", &f.personal), ("PATH", &without_bun)]);
    let variables = [("HOME", &*f.home), ("CODEX_HOME", &f.codex), ("PATH", &without_bun)];
    f.process(103, &variables, &["/usr/bin/echo", "codex", "app-server"]);
    let before = snapshot(&f.home);
    let result = f.run(&["status", "--json"]).passed();
    let report = result.json();
    let found: Vec<_> = report["codex"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| json!([item["home"], item["bunOnAppServerPath"]]))
        .collect();
    assert_eq!(found, [json!([f.codex, true]), json!([other, null]), json!([f.personal, false])]);
    let warning = format!("Warning: {}: bun is missing from a running Codex app-server PATH", f.personal);
    assert!(result.err.starts_with(&warning) && result.err.lines().count() == 1, "{}", result.err);
    assert!(result.err.contains("Codex cannot start or resume tasks"));
    assert!(!format!("{}{}", result.out, result.err).contains("never-print-this"));
    assert_eq!(snapshot(&f.home), before);
    let text = f.run(&["status"]).passed();
    for value in ["true", "false", "null"] {
        assert!(text.out.contains(&format!("bun on app-server PATH={value}")));
    }
    assert_eq!(text.err, result.err);
    // The plugin of 2.0.0 starts `asb`, so Bun is no question for this home.
    write(format!("{}/plugins/cache/asb/asb-bridge/0.16.0/.mcp.json", f.personal), repository("bridge/.mcp.json"));
    let result = f.run(&["status"]).passed();
    assert!(!result.out.contains("PATH=false") && result.err.is_empty(), "{}", result.err);
}

#[test]
fn app_server_bun_lookup_follows_executable_files_and_rejects_directories_and_nonexecutables() {
    let f = Fixture::new();
    let (bin, bun) = (f.at("desktop-bin"), f.at("desktop-bin/bun"));
    fs::create_dir(&bin).unwrap();
    symlink(format!("{}/bun", f.bin), &bun).unwrap();
    f.app_server(101, &[("HOME", &f.home), ("PATH", &bin)]);
    assert_eq!(f.bun_on_path(), Some(true));
    fs::remove_file(&bun).unwrap();
    symlink(&f.bin, &bun).unwrap();
    assert_eq!(f.bun_on_path(), Some(false));
    write(&bun, "#!/bin/sh\n");
    assert_eq!(f.bun_on_path(), Some(false));
    chmod(&bun, 0o755);
    assert_eq!(f.bun_on_path(), Some(true));
}

#[test]
fn app_server_bun_lookup_uses_its_own_working_directory_for_relative_and_empty_path_entries() {
    let f = Fixture::new();
    let process = f.app_server(101, &[("HOME", &f.home), ("PATH", "bin")]);
    assert_eq!(f.bun_on_path(), None);
    symlink(f.temporary.path(), format!("{process}/cwd")).unwrap();
    assert_eq!(f.bun_on_path(), Some(true));
    f.app_server(101, &[("HOME", &f.home), ("PATH", "")]);
    assert_eq!(f.bun_on_path(), Some(false));
    fs::remove_file(format!("{process}/cwd")).unwrap();
    symlink(&f.bin, format!("{process}/cwd")).unwrap();
    assert_eq!(f.bun_on_path(), Some(true));
}

#[test]
fn app_server_bun_lookup_is_conservative_with_multiple_processes_and_unreadable_data() {
    let mut f = Fixture::new();
    let without_bun = f.at("desktop-bin");
    fs::create_dir(&without_bun).unwrap();
    f.app_server(101, &[("HOME", &f.home), ("PATH", &f.bin)]);
    assert_eq!(f.bun_on_path(), Some(true));
    let unreadable = f.app_server(102, &[]);
    fs::remove_file(format!("{unreadable}/environ")).unwrap();
    fs::create_dir(format!("{unreadable}/environ")).unwrap();
    assert_eq!(f.bun_on_path(), None);
    f.app_server(103, &[("CODEX_HOME", &f.codex), ("PATH", &without_bun)]);
    assert_eq!(f.bun_on_path(), Some(false));
    f.app_server(103, &[("CODEX_HOME", &f.personal), ("PATH", &without_bun)]);
    assert_eq!(f.bun_on_path(), None);
    fs::remove_dir_all(unreadable).unwrap();
    assert_eq!(f.bun_on_path(), Some(true));
    f.app_server(101, &[("HOME", &f.home)]);
    assert_eq!(f.bun_on_path(), None);
    let missing = f.at("missing");
    let found =
        f.with(|options| codex_bun_on_path(&f.codex, &BridgeOptions { proc_root: &missing, ..options.clone() }));
    assert_eq!(found.unwrap(), None);
    f.old_plugin(&f.codex);
    f.app_server(101, &[("HOME", &f.home), ("PATH", &without_bun)]);
    f.platform = Platform::MacOs;
    let result = f.run(&["status", "--json"]).passed();
    assert!(result.json()["codex"].as_array().unwrap().iter().all(|item| item["bunOnAppServerPath"].is_null()));
    assert_eq!(result.err, "");
}

/// For a Codex that still has the plugin of 1.x after the command, as one with a stopped update.
#[test]
fn bridge_install_warns_without_failure_when_only_the_app_server_path_lacks_bun() {
    let f = Fixture::new();
    let without_bun = f.at("desktop-bin");
    fs::create_dir(&without_bun).unwrap();
    f.old_plugin(&f.codex);
    f.app_server(101, &[("CODEX_HOME", &f.codex), ("PATH", &without_bun)]);
    let result = f.run(&["install", "--codex-home", &f.codex]).passed();
    assert_owned(&format!("{}/skills/bridge", f.codex), "codex");
    assert!(result.out.contains("installed"));
    assert!(result.err.contains("bun is missing from a running Codex app-server PATH"));
    assert!(result.err.contains(&format!("asb bridge uninstall --codex-home '{}'", f.codex)));
    assert!(result.err.contains("restart Codex"));
}

/// The look for that warning comes after the last change, so it stops nothing.
#[test]
fn a_plugin_cache_that_asb_cannot_read_after_the_install_is_no_error() {
    let f = Fixture::new();
    f.program(
        "codex",
        "if [ \"$1 $2\" = 'plugin add' ]; then\n\
           mkdir -p \"$CODEX_HOME/plugins/cache/asb\"; echo x > \"$CODEX_HOME/plugins/cache/asb/asb-bridge\"\nfi\n",
    );
    let result = f.run(&["install", "--codex-home", &f.codex, "--claude"]).passed();
    assert!(Path::new(&f.codex).join("plugins/cache/asb/asb-bridge").is_file());
    let lines = format!(
        "Codex {}: installed\nClaude {}: installed\n{CODEX_STEP}\n{GUIDE_STEP}\n{UPGRADE_STEP}\n",
        f.codex, f.claude
    );
    assert_eq!((result.out, result.err), (lines, String::new()));
}

#[test]
fn codex_version_checks_use_a_temporary_home_and_remove_it_after_success_and_failure() {
    let mut f = Fixture::new();
    let temporary_root = f.at("version-tmp");
    fs::create_dir(&temporary_root).unwrap();
    f.program(
        "codex",
        "[ -d \"$CODEX_HOME\" ] || exit 90\n[ \"$BRIDGE_VERSION_SENTINEL\" = preserved ] || exit 91\n\
         printf helper > \"$CODEX_HOME/version-helper\"\nif [ \"$BRIDGE_VERSION_FAIL\" = 1 ]; then exit 1; fi\nprintf 'codex 2.1.224\\n'\n",
    );
    f.env.insert("TMPDIR".into(), temporary_root.clone());
    f.env.insert("BRIDGE_VERSION_SENTINEL".into(), "preserved".into());
    let before = snapshot(&f.home);
    let mut generated = Vec::new();
    for (failure, wanted) in [("0", json!("codex 2.1.224")), ("1", Value::Null)] {
        f.env.insert("BRIDGE_VERSION_FAIL".into(), failure.into());
        let report = f.report();
        let calls = f.calls();
        assert_eq!(report["versions"]["codex"], wanted);
        let homes: Vec<_> = report["codex"].as_array().unwrap().iter().map(|item| item["home"].clone()).collect();
        assert_eq!(homes, [json!(f.codex), json!(f.personal)]);
        let call: Vec<_> = calls.iter().find(|line| line.starts_with("codex|")).unwrap().split('|').collect();
        assert_eq!(call[2], "--version");
        assert!(call[1].starts_with(&format!("{temporary_root}/asb-bridge-version-")), "{}", call[1]);
        generated.push(call[1].to_owned());
        assert!(read_dir_sorted(&temporary_root).unwrap().is_empty());
        assert_eq!(snapshot(&f.home), before);
        for tool in ["bun", "claude"] {
            assert!(calls.contains(&format!("{tool}|{}|--version", f.codex)));
        }
    }
    assert_ne!(generated[0], generated[1]);
}

#[test]
fn bridge_all_selects_only_detected_codex_homes_with_config_and_the_existing_claude_home() {
    let f = Fixture::new();
    f.run(&["install", "--all"]).passed();
    for home in [&f.codex, &f.personal] {
        assert_owned(&format!("{home}/skills/bridge"), "codex");
    }
    assert_owned(&format!("{}/skills/bridge", f.claude), "claude");
    assert!(f.calls().iter().all(|line| !line.contains(".codex-other")));
    assert!(read_dir_sorted(f.at("home/.codex-other")).unwrap().is_empty());
}

#[test]
fn modified_unlisted_and_invalid_ownership_files_refuse_before_external_mutations() {
    let f = Fixture::new();
    let directory = format!("{}/skills/bridge", f.codex);
    f.run(&["install", "--codex-home", &f.codex]).passed();
    let record = format!("{directory}/.asb-bridge.json");
    let initial = read(&record);
    let hash = "a".repeat(64);
    let names = [
        "../outside",
        "/outside",
        "agents//file",
        "agents/../outside",
        ".asb-bridge.json",
        "agents\\file",
        "agents/\nfile",
    ];
    let mut records: Vec<_> =
        names.iter().map(|name| json!({ "owner": "asb-bridge", "files": { *name: hash } }).to_string()).collect();
    records.push(json!({ "owner": "asb-bridge", "files": {} }).to_string());
    records.push(json!({ "owner": "asb-bridge", "files": { "SKILL.md": "invalid" } }).to_string());
    records.push("{".into());
    let mut variants: Vec<Box<dyn Fn()>> = vec![
        Box::new(|| write(format!("{directory}/SKILL.md"), "User edit\n")),
        Box::new(|| write(format!("{directory}/extra.txt"), "User extra\n")),
        Box::new(|| fs::remove_file(format!("{directory}/agents/openai.yaml")).unwrap()),
    ];
    let record = &record;
    variants.extend(records.iter().map(|text| Box::new(move || write(record, text)) as Box<dyn Fn()>));
    for change in variants {
        f.run(&["install", "--codex-home", &f.codex, "--force"]).passed();
        assert_eq!(read(record), initial);
        change();
        f.calls();
        let before = snapshot(&f.home);
        for command in ["install", "uninstall"] {
            let result = f.run(&[command, "--codex-home", &f.codex]).refused(" bridge skill");
            assert!(result.err.contains("foreign") || result.err.contains("modified"));
            assert!(f.calls().is_empty());
            assert_eq!(snapshot(&f.home), before);
        }
    }
}

#[test]
fn linked_skill_destinations_and_parents_are_never_followed_including_with_force() {
    let f = Fixture::new();
    let outside = f.at("outside");
    write(format!("{outside}/SKILL.md"), "Outside file\n");
    let before_outside = snapshot(&outside);
    for home in [&f.codex, &f.claude] {
        for destination in ["skills", "skills/bridge"] {
            let linked = format!("{home}/{destination}");
            fs::create_dir_all(Path::new(&linked).parent().unwrap()).unwrap();
            symlink(&outside, &linked).unwrap();
            let before = snapshot(&f.home);
            for command in ["install", "uninstall"] {
                let target = if *home == f.codex { vec!["--codex-home", home] } else { vec!["--claude"] };
                f.run(&[&[command], &target[..], &["--force"]].concat()).refused("linked or non-directory");
                assert!(f.calls().is_empty());
                assert_eq!((snapshot(&f.home), snapshot(&outside)), (before.clone(), before_outside.clone()));
            }
            fs::remove_file(linked).unwrap();
        }
    }
}

#[test]
fn force_removes_internal_skill_links_without_removing_outside_files() {
    let f = Fixture::new();
    let (directory, outside) = (format!("{}/skills/bridge", f.codex), f.at("outside"));
    f.run(&["install", "--codex-home", &f.codex]).passed();
    write(format!("{outside}/keep.txt"), "Outside file\n");
    symlink(&outside, format!("{directory}/linked-folder")).unwrap();
    symlink(format!("{outside}/keep.txt"), format!("{directory}/linked-file")).unwrap();
    f.calls();
    f.run(&["install", "--codex-home", &f.codex]).refused("modified");
    assert!(f.calls().is_empty());
    f.run(&["install", "--codex-home", &f.codex, "--force"]).passed();
    assert_eq!(read(format!("{outside}/keep.txt")), "Outside file\n");
    assert_owned(&directory, "codex");
}

#[test]
fn claude_configuration_override_and_cli_argument_validation_stay_within_explicit_targets() {
    let mut f = Fixture::new();
    let other = f.at("claude-config");
    f.env.insert("CLAUDE_CONFIG_DIR".into(), other.clone());
    f.run(&["install", "--claude"]).passed();
    assert_owned(&format!("{other}/skills/bridge"), "claude");
    assert!(!Path::new(&f.claude).join("skills").exists());
    let before = snapshot(&f.home);
    let with_break = format!("{}\n", f.codex);
    for args in [
        &["install", "--codex-home"][..],
        &["install", "--codex-home", "relative"],
        &["install", "--codex-home", &with_break],
        &["install", "--unknown"],
        &["install", "--all", "--claude"],
        &["status", "--force"],
        &["uninstall", "--json"],
    ] {
        assert_eq!(f.run(args).code, 1);
        assert!(f.calls().is_empty());
        assert_eq!(snapshot(&f.home), before);
    }
}

#[test]
fn status_uses_shipped_plugin_metadata_without_bridge_package_json_and_missing_root_refuses_writes() {
    let f = Fixture::new();
    fs::remove_dir_all(&f.root).unwrap();
    fs::create_dir(&f.root).unwrap();
    let before = snapshot(&f.home);
    for command in ["install", "uninstall"] {
        f.run(&[command, "--codex-home", &f.codex]).refused("Missing ASB Bridge runtime file");
        assert!(f.calls().is_empty());
        assert_eq!(snapshot(&f.home), before);
    }
    f.run(&["status"]).refused("Cannot read properties of null (reading 'version')");
    write(format!("{}/bridge/.codex-plugin/plugin.json", f.root), "{\"version\":\"0.3.0\"}\n");
    assert_eq!(f.report()["codex"][0]["plugin"]["expectedVersion"], "0.3.0");

    // Each file of the package that an install checks first, in its order.
    let files = [
        ".agents/plugins/marketplace.json",
        "bridge/bin/asb",
        "bridge/dist/opencode.js",
        "bridge/agent-skills/opencode/bridge/SKILL.md",
    ];
    for file in files {
        f.run(&["install", "--claude"]).refused(&format!("Missing ASB Bridge runtime file: {file}\n"));
        write(format!("{}/{file}", f.root), "x");
    }
}

/// A Claude home and a shared home with made-up registries.
struct Registries {
    f: Fixture,
    shared: String,
    source: String,
    target: String,
    key: String,
    key_text: String,
}

const ROW: &str = "{ \"pid\": 101, \"sessionId\": \"synthetic-source\" }\n";

impl Registries {
    fn new() -> Self {
        let f = Fixture::new();
        let shared = f.at("home/.claude-shared");
        let (source, target) = (format!("{}/sessions", f.claude), format!("{shared}/sessions"));
        for folder in [&source, &target] {
            fs::create_dir_all(folder).unwrap();
        }
        for folder in [&f.home, &f.claude, &shared, &source, &target] {
            chmod(folder, 0o700);
        }
        let key = format!("101.{}.key", "a".repeat(64));
        let key_text = format!("{{\"peerToken\":\"{}\",\"procStart\":\"101\"}}\n", "b".repeat(32));
        write_with_mode(format!("{source}/101.json"), ROW, 0o600);
        write_with_mode(format!("{source}/{key}"), &key_text, 0o600);
        write_with_mode(format!("{target}/202.json"), "{\"pid\":202,\"sessionId\":\"synthetic-target\"}\n", 0o600);
        Self { f, shared, source, target, key, key_text }
    }

    #[track_caller]
    fn refused(&self, text: &str) {
        self.refused_with(&self.shared, text);
    }

    /// The refusal of a shared home, with no change.
    #[track_caller]
    fn refused_with(&self, shared: &str, text: &str) {
        let before = snapshot(&self.f.home);
        let error = link_claude_registry(&self.f.claude, shared, Platform::Linux).unwrap_err().to_string();
        assert!(error.contains(text), "{error}");
        assert_eq!(snapshot(&self.f.home), before);
    }
}

#[test]
fn claude_registry_linking_preserves_both_registries_keeps_a_private_original_backup_and_is_repeatable() {
    let r = Registries::new();
    let (mut merged, original) = (snapshot(&r.target), snapshot(&r.source));
    merged.extend(original.clone());
    let others = ["settings.json", "credentials.json", "transcript.jsonl"];
    for name in others {
        write(format!("{}/{name}", r.f.claude), format!("Synthetic {name}\n"));
    }
    let result = link_claude_registry(&r.f.claude, &r.shared, Platform::Linux).unwrap();
    assert_eq!(result.registry, r.target);
    let backup = result.backup.unwrap();
    assert_eq!(fs::read_link(&r.source).unwrap(), Path::new(&r.target));
    assert_eq!(snapshot(&backup), original);
    for folder in [Path::new(&backup).parent().unwrap(), Path::new(&backup), Path::new(&r.target)] {
        assert_eq!(mode_of(folder), 0o700);
    }
    assert_eq!(snapshot(&r.target), merged);
    for name in ["101.json", &r.key] {
        assert_eq!(mode_of(format!("{}/{name}", r.target)), 0o600);
    }
    for name in others {
        assert_eq!(read(format!("{}/{name}", r.f.claude)), format!("Synthetic {name}\n"));
    }
    let before = snapshot(&r.f.home);
    let result = r.f.run(&["link-claude", &r.f.claude, &r.shared]).passed();
    assert_eq!(result.out, format!("Claude {}: registry {}; already linked\n", r.f.claude, r.target));
    assert_eq!(link_claude_registry(&r.f.claude, &r.shared, Platform::Linux).unwrap().backup, None);
    assert_eq!(snapshot(&r.f.home), before);
    assert!(r.f.calls().is_empty());
    r.f.run(&["uninstall", "--claude"]).passed();
    assert_eq!((snapshot(&r.target), snapshot(&backup)), (merged, original));
    assert_eq!(fs::read_link(&r.source).unwrap(), Path::new(&r.target));
}

#[test]
fn claude_registry_linking_permits_identical_files_and_refuses_conflicts_before_any_write() {
    let r = Registries::new();
    let shared_row = format!("{}/101.json", r.target);
    write_with_mode(&shared_row, "{\"pid\":101,\"sessionId\":\"other\"}\n", 0o600);
    r.refused("Conflicting registry file: 101.json");
    write_with_mode(&shared_row, ROW, 0o600);
    let existing = fs::metadata(&shared_row).unwrap().ino();
    let result = r.f.run(&["link-claude", &r.f.claude, &r.shared]).passed();
    assert!(result.out.contains("; linked; original registry backup "), "{}", result.out);
    assert_eq!(fs::metadata(&shared_row).unwrap().ino(), existing);
}

#[test]
fn claude_registry_linking_refuses_world_writable_json_metadata_without_permission_changes() {
    for is_source in [true, false] {
        let r = Registries::new();
        let file = if is_source { format!("{}/101.json", r.source) } else { format!("{}/202.json", r.target) };
        chmod(&file, 0o666);
        r.refused("Unsafe registry file");
        assert_eq!(mode_of(file), 0o666);
    }
}

#[test]
fn claude_registry_linking_refuses_group_readable_or_group_writable_ipc_keys() {
    for is_source in [true, false] {
        for mode in [0o640, 0o620] {
            let r = Registries::new();
            let file = format!("{}/{}", if is_source { &r.source } else { &r.target }, r.key);
            write_with_mode(&file, &r.key_text, mode);
            r.refused("Unsafe registry file");
            assert_eq!(mode_of(file), mode);
        }
    }
}

#[test]
fn claude_registry_linking_refuses_unknown_files_invalid_json_nonfiles_and_linked_leaves() {
    for (name, text, error) in [
        ("settings.json", "{}", "Unsupported registry entry"),
        (".heartbeat", "{}", "Unsupported registry entry"),
        ("303.json", "{", "Invalid registry JSON"),
        ("303.json", "directory", "Unsafe registry file"),
        ("303.json", "link", "ELOOP"),
    ] {
        let r = Registries::new();
        let file = format!("{}/{name}", r.source);
        match text {
            "directory" => fs::create_dir(file).unwrap(),
            "link" => symlink(format!("{}/202.json", r.target), file).unwrap(),
            text => write_with_mode(file, text, 0o600),
        }
        r.refused(error);
    }
}

#[test]
fn claude_registry_linking_refuses_public_targets_changed_links_unsafe_parents_and_path_containment() {
    let r = Registries::new();
    chmod(&r.target, 0o755);
    r.refused("private (0700)");
    chmod(&r.target, 0o700);
    let alias = format!("{}/shared-alias", r.f.home);
    symlink(&r.shared, &alias).unwrap();
    r.refused_with(&alias, "linked or non-directory");
    r.refused_with(&r.f.claude, "must not contain");
    let nested = format!("{}/nested", r.source);
    fs::create_dir_all(format!("{nested}/sessions")).unwrap();
    r.refused_with(&nested, "must not contain");
    fs::remove_dir_all(nested).unwrap();
    chmod(&r.shared, 0o777);
    r.refused("Unsafe registry parent");
    chmod(&r.shared, 0o700);
    fs::remove_dir_all(&r.source).unwrap();
    symlink(&r.f.claude, &r.source).unwrap();
    r.refused("Registry link has another target");
}

#[test]
fn claude_registry_cli_requires_exactly_two_explicit_absolute_homes_and_never_installs_detected_targets() {
    let r = Registries::new();
    let before = snapshot(&r.f.home);
    let (home, shared, with_break) = (&*r.f.claude, &*r.shared, format!("{}\n", r.shared));
    for args in
        [&[][..], &[home], &[home, shared, "--force"], &["--all", shared], &["relative", shared], &[home, &with_break]]
    {
        assert_eq!(r.f.run(&[&["link-claude"], args].concat()).code, 1);
        assert_eq!(snapshot(&r.f.home), before);
        assert!(r.f.calls().is_empty());
    }
}

/// `bridge-windows.test.mjs` 57
#[test]
fn the_link_claude_command_is_refused_on_windows() {
    let mut f = Fixture::new();
    f.platform = Platform::Windows;
    let result = f.run(&["link-claude", r"C:\a", r"C:\b"]);
    let text = "ASB Bridge failed: Linking Claude session folders is not supported on Windows.\n";
    assert_eq!((result.code, &*result.out, &*result.err), (1, "", text));
}

#[test]
fn opencode_install_writes_the_plugin_bundle_and_skill_and_leaves_opencode_json_untouched() {
    let f = Fixture::new();
    let settings = "{\"$schema\":\"https://opencode.ai/config.json\"}\n";
    write(format!("{}/opencode.json", f.opencode), settings);
    f.opencode_program();
    let before = snapshot(&f.home);
    let result = f.run(&["install", "--opencode"]).passed();
    assert!(result.out.contains(&format!("OpenCode {}: installed {}\n", f.opencode, version())));
    let plugin = format!("{}/plugins/asb-bridge", f.opencode);
    assert_eq!(skill_state(&plugin).unwrap(), SkillState::Ok);
    assert_eq!(skill_state(&format!("{}/skills/bridge", f.opencode)).unwrap(), SkillState::Ok);
    let package =
        json!({ "name": "asb-bridge", "version": version(), "type": "module", "exports": { ".": "./index.js" } });
    assert_eq!(read_json(format!("{plugin}/package.json")), package);
    let state = f.at("home/.local/state/opencode/plugin-state/asb-bridge");
    let baked = json!({ "schema": 1, "claudeConfigDir": f.claude, "stateDir": state });
    assert_eq!(read_json(format!("{plugin}/asb-bridge.json")), baked);
    assert_eq!(fs::read(format!("{plugin}/index.js")).unwrap(), repository("bridge/dist/opencode.js"));
    assert_eq!(read(format!("{}/opencode.json", f.opencode)), settings);
    assert_eq!(without(snapshot(&f.home), &[".config/opencode"]), without(before, &[".config/opencode"]));
}

#[test]
fn opencode_install_is_repeatable_and_refuses_modified_or_foreign_folders_without_force() {
    let f = Fixture::new();
    f.opencode_program();
    f.run(&["install", "--opencode"]).passed();
    f.run(&["install", "--opencode"]).passed();
    let bundle = format!("{}/plugins/asb-bridge/index.js", f.opencode);
    write(&bundle, "// modified\n");
    f.run(&["install", "--opencode"]).refused("modified");
    f.run(&["install", "--opencode", "--force"]).passed();
    assert_ne!(read(bundle), "// modified\n");
    assert_eq!(read_dir_sorted(format!("{}/plugins", f.opencode)).unwrap(), ["asb-bridge"]);
}

#[test]
fn opencode_all_installs_only_when_the_config_folder_exists_and_uninstall_removes_the_plugin_and_skill() {
    let f = Fixture::new();
    f.opencode_program();
    f.run(&["install", "--all"]).passed();
    assert!(!Path::new(&f.opencode).exists());
    fs::create_dir_all(&f.opencode).unwrap();
    f.run(&["install", "--all"]).passed();
    assert!(Path::new(&f.opencode).join("plugins/asb-bridge/index.js").exists());
    f.run(&["uninstall", "--opencode"]).passed();
    assert!(!Path::new(&f.opencode).join("plugins/asb-bridge").exists());
    assert!(!Path::new(&f.opencode).join("skills/bridge").exists());
}

#[test]
fn a_foreign_opencode_plugin_folder_refuses_install_before_any_codex_call_or_skill_write() {
    let f = Fixture::new();
    write(format!("{}/plugins/asb-bridge/index.js", f.opencode), "User file\n");
    let before = snapshot(&f.home);
    let targets = ["--codex-home", &f.codex, "--claude", "--opencode", "--opencode-config", &f.opencode];
    f.run(&[&["install"], &targets[..]].concat()).refused("ASB will not change a foreign OpenCode plugin");
    assert!(f.calls().is_empty());
    assert_eq!(snapshot(&f.home), before);
}

#[test]
fn a_changed_opencode_skill_refuses_uninstall_before_any_codex_call_and_keeps_the_plugin_folder() {
    let f = Fixture::new();
    let targets = ["--codex-home", &f.codex, "--opencode", "--opencode-config", &f.opencode];
    f.run(&[&["install"], &targets[..]].concat()).passed();
    write(format!("{}/skills/bridge/SKILL.md", f.opencode), "User edit\n");
    f.calls();
    let before = snapshot(&f.home);
    f.run(&[&["uninstall"], &targets[..]].concat()).refused("ASB will not change a modified bridge skill");
    assert!(f.calls().is_empty());
    assert_eq!(skill_state(&format!("{}/plugins/asb-bridge", f.opencode)).unwrap(), SkillState::Ok);
    assert_eq!(snapshot(&f.home), before);
}

#[test]
fn parse_debug_paths_reads_key_value_lines_with_either_line_ending() {
    let parsed = |text: &str| json!(parse_debug_paths(text).into_iter().collect::<BTreeMap<_, _>>());
    assert_eq!(parsed("Config: /tmp/c\nstate = /tmp/s\n"), json!({ "config": "/tmp/c", "state": "/tmp/s" }));
    assert_eq!(
        parsed("CONFIG=C:\\Users\\a\\AppData\\Roaming\\opencode\r\nState: C:\\Users\\a\\AppData\\Local\\opencode\r\n"),
        json!({ "config": "C:\\Users\\a\\AppData\\Roaming\\opencode", "state": "C:\\Users\\a\\AppData\\Local\\opencode" })
    );
    assert_eq!(parsed(""), json!({}));
    assert_eq!(parsed("nonsense\nconfig: /tmp/only\n"), json!({ "config": "/tmp/only" }));
}

#[test]
fn parse_debug_paths_reads_the_opencode_2_1_4_form() {
    // `opencode debug paths` of OpenCode 2.1.4, captured in the temporary environment of bridge/test/native-opencode.ts.
    let folders = [
        ("home", "home"),
        ("data", "data/opencode"),
        ("cache", "cache/opencode"),
        ("config", "config/opencode"),
        ("state", "state/opencode"),
        ("tmp", "tmp/opencode"),
        ("bin", "cache/opencode/bin"),
        ("log", "data/opencode/log"),
        ("repos", "data/opencode/repos"),
        ("db", "data/opencode/opencode.db"),
    ];
    let folder = "/tmp/opencode-native-Y9j1z1";
    let output: String = folders.iter().map(|(name, path)| format!("{name:<10} {folder}/{path}\n")).collect();
    let wanted: Vec<_> = folders.iter().map(|(name, path)| ((*name).to_owned(), format!("{folder}/{path}"))).collect();
    assert_eq!(parse_debug_paths(&output).into_iter().collect::<Vec<_>>(), wanted);
    let with_spaces =
        parse_debug_paths("config     /home/a b/.config/opencode\r\nstate      C:\\Users\\a b\\opencode\r\n");
    assert_eq!(
        (&*with_spaces["config"], &*with_spaces["state"]),
        ("/home/a b/.config/opencode", "C:\\Users\\a b\\opencode")
    );
}

#[test]
fn opencode_paths_prefers_opencode_config_then_debug_paths_then_xdg() {
    let mut f = Fixture::new();
    f.env.insert("PATH".into(), f.bin.clone());
    let paths = |config: &str, state: &str| OpencodePaths { config: config.into(), state: state.into() };
    let xdg_state = f.at("home/.local/state/opencode");
    let from_xdg = paths(&f.opencode, &xdg_state);
    let read = |f: &Fixture| f.with(opencode_paths).unwrap();
    // 1. Explicit config wins and nothing is executed.
    let explicit = f.with(|options| {
        opencode_paths(&BridgeOptions { opencode_config: Some("/tmp/explicit".into()), ..options.clone() })
    });
    assert_eq!(explicit.unwrap(), paths("/tmp/explicit", &xdg_state));
    // 2. No binary: XDG fallbacks.
    assert_eq!(read(&f), from_xdg);
    // 3. A stand-in that prints debug paths.
    f.program(
        "opencode",
        "[ \"$*\" = 'debug paths' ] || exit 1\nprintf 'config: /tmp/from-debug\\nstate = /tmp/state-debug\\n'\n",
    );
    assert_eq!(read(&f), paths("/tmp/from-debug", "/tmp/state-debug"));
    // 4. A failing binary falls back to XDG.
    f.program("opencode", "exit 1\n");
    assert_eq!(read(&f), from_xdg);
    // 5. Without XDG, the process home is the default (HOME of the options is not read here).
    f.env.retain(|name, _| name == "PATH" || name == "HOME");
    let own = f.with(|options| opencode_paths(&BridgeOptions { os_home: Some("/own"), ..options.clone() }));
    assert_eq!(own.unwrap(), paths("/own/.config/opencode", "/own/.local/state/opencode"));
}

/// The command line gives the environment of its process.
#[test]
fn opencode_paths_without_options_env_reads_xdg_config_home_and_xdg_state_home_of_the_process() {
    let mut f = Fixture::new();
    let program = f.real_program();
    f.env.insert("PATH".into(), f.bin.clone());
    for (config, state) in [(f.at("config"), f.at("state")), (String::new(), String::new())] {
        f.env.insert("XDG_CONFIG_HOME".into(), config.clone());
        f.env.insert("XDG_STATE_HOME".into(), state.clone());
        let report = f.run_program(&program, &["bridge", "status", "--json"]).passed().json();
        let or = |folder: String, own: &str| if folder.is_empty() { f.at(own) } else { folder };
        assert_eq!(report["opencode"]["config"], format!("{}/opencode", or(config, "home/.config")));
        // The reader of the sessions looks in the same folder.
        let folder = default_open_code_state_dir(&f.env, &f.home);
        assert_eq!(folder, format!("{}/opencode", or(state, "home/.local/state")));
        assert_eq!(report["opencode"]["stateDir"], format!("{folder}/plugin-state/asb-bridge"));
    }
}

#[test]
fn a_codex_cmd_runs_through_cmd_exe_with_each_part_quoted_and_a_part_that_cmd_exe_would_change_is_refused() {
    let file = r"C:\Users\a b\AppData\Roaming\npm\codex.cmd";
    let line =
        command_line(file, &["plugin", "marketplace", "add", r"C:\Program Files\asb"], Platform::Windows).unwrap();
    let quoted = format!(r#"""{file}" "plugin" "marketplace" "add" "C:\Program Files\asb"""#);
    let args = ["/d", "/s", "/c", &quoted].map(str::to_owned).to_vec();
    assert_eq!(line, CommandLine { command: "cmd.exe".into(), args, windows_verbatim_arguments: true });
    assert_eq!(command_line(r"C:\x\CODEX.BAT", &["--version"], Platform::Windows).unwrap().command, "cmd.exe");
    for (platform, direct) in [
        (Platform::Windows, r"C:\x\codex.exe"),
        (Platform::Linux, "/usr/bin/codex.cmd"),
        (Platform::Linux, "/tools/opencode.sh"),
    ] {
        let args = vec!["--version".to_owned()];
        let wanted = CommandLine { command: direct.into(), args, windows_verbatim_arguments: false };
        assert_eq!(command_line(direct, &["--version"], platform).unwrap(), wanted);
    }
    for bad in ["\"", "%PATH%", "^", "&", "|", "<", ">", "!", "\r", "\n"] {
        let refused = |file: &str, args: &[&str]| command_line(file, args, Platform::Windows).unwrap_err().to_string();
        let text = "This path cannot go to codex.cmd safely.";
        assert_eq!(refused(file, &["plugin", &format!("C:\\a{bad}b")]), text, "{bad:?}");
        assert_eq!(refused(&format!("C:\\a{bad}b\\codex.cmd"), &[]), text, "{bad:?}");
    }
}

#[test]
fn bridge_status_normalizes_only_windows_verbatim_marketplace_paths() {
    for (source, expected) in [
        (r"\\?\C:\x\agent-switch-board", r"C:\x\agent-switch-board"),
        (r"\\?\UNC\server\share\agent-switch-board", r"\\server\share\agent-switch-board"),
        ("/opt/agent-switch-board", "/opt/agent-switch-board"),
        (r"\\?\Volume{test}\agent-switch-board", r"\\?\Volume{test}\agent-switch-board"),
    ] {
        let mut f = Fixture::new();
        f.platform = Platform::Windows;
        write(format!("{}/config.toml", f.codex), format!("[marketplaces.asb]\nsource = {}\n", json!(source)));
        assert_eq!(f.codex_report(&f.codex)["marketplace"]["source"], expected);
        let text = f.run(&["status"]).passed().out;
        assert!(text.contains(&format!("Codex {}: marketplace {expected};", f.codex)), "{text}");
    }
}

/// The marketplace of the user can have a text that no UTF-8 file name has.
#[test]
fn bridge_status_keeps_a_lone_surrogate_of_the_marketplace_source() {
    let f = Fixture::new();
    for (source, expected) in [
        (r"\ud83d", r"\ud83d"),
        (r"\\\\?\\C:\\\ud83d", r"C:\\\ud83d"),
        (r"\\\\?\\UNC\\\udc00x", r"\\\\\udc00x"),
        (r"\\\\?\\C:\ud83d", r"\\\\?\\C:\ud83d"),
        ("/a\u{fffd}b", "/a\u{fffd}b"),
    ] {
        write(format!("{}/config.toml", f.codex), format!("[marketplaces.asb]\nsource = \"{source}\"\n"));
        let out = f.run(&["status", "--json"]).passed().out;
        assert!(out.contains(&format!("\"marketplace\":{{\"installed\":true,\"source\":\"{expected}\"}}")), "{out}");
    }
}

#[test]
fn send_name_t5_claude_rules_4_and_7_are_exact_and_other_rules_stay_unchanged() {
    let skill = String::from_utf8(repository("bridge/agent-skills/claude/bridge/SKILL.md")).unwrap();
    let rule_7 = skill.find("7. ").unwrap();
    let unchanged: Vec<_> = skill[..rule_7].split('\n').filter(|line| !line.starts_with("4. ")).collect();
    let hash = sha256_hex(unchanged.join("\n").as_bytes());
    assert_eq!(hash, "bc78b68eb280db6a9aa70a980475a3f64158ba8fc2e4b4df6d9c40ddbae2e387");
    let rule_4 = "4. Send all in one message. Put more than about 2,000 characters in a file, and send the path.";
    assert_eq!(skill.split('\n').find(|line| line.starts_with("4. ")), Some(rule_4));
    let text = "7. An `asb:<m>/<h>` or `asb:1/...` session reference is not a `SendMessage` target. Never take an ID out of it. Send to the `Send name` of `asb agent resolve-session <reference>`, else to the `live:` name of `asb agent open-session <reference> --wait 20`. Else tell the user.";
    assert_eq!(skill[rule_7..skill.find("\n8. ").unwrap()].trim_end(), text);
}

#[test]
fn bridge_status_reports_extra_claude_homes_and_live_receiver_ids() {
    let f = Fixture::new();
    let (extra, absent) = (f.at("claude-work"), f.at("claude-none"));
    f.run(&["install", "--claude"]).passed();
    fs::create_dir(&extra).unwrap();
    let own = std::process::id();
    for (name, row) in [
        ("live", json!({ "pid": own, "sessionId": "s1", "entrypoint": "claude-desktop" })),
        ("plain", json!({ "pid": own, "sessionId": "s2" })),
        ("dead", json!({ "pid": i32::MAX, "sessionId": "s3", "entrypoint": "claude-desktop" })),
        ("receiver", json!({ "pid": own, "sessionId": "r1", "entrypoint": "codex-asb-bridge" })),
        ("receiverNoId", json!({ "pid": own, "sessionId": 7, "entrypoint": "codex-asb-bridge" })),
        ("deadReceiver", json!({ "pid": i32::MAX, "sessionId": "r2", "entrypoint": "codex-asb-bridge" })),
        ("opencode", json!({ "pid": own, "sessionId": "o1", "entrypoint": "opencode-asb-bridge" })),
        ("relay", json!({ "pid": own, "sessionId": "x1", "entrypoint": "asb-relay" })),
    ] {
        write(format!("{}/sessions/{name}.json", f.claude), row.to_string());
    }
    let with_slash = format!("{extra}/");
    let homes = ["--claude-home", &f.claude, "--claude-home", &with_slash, "--claude-home", &absent];
    let report = f.run(&[&["status", "--claude-home", &extra, "--json"], &homes[..]].concat()).passed().json();
    let row = |home: &str, detected: bool, skill: &str, current: Value| json!({ "home": home, "detected": detected, "skill": skill, "skillCurrent": current });
    let wanted = [
        row(&extra, true, "missing", Value::Null),
        row(&f.claude, true, "ok", json!(true)),
        row(&absent, false, "missing", Value::Null),
    ];
    assert_eq!(report["claudeHomes"], json!(wanted));
    assert_eq!((&report["liveReceivers"], &report["liveReceiverSessions"]), (&json!(2), &json!(["r1"])));
    let opencode = &report["opencode"];
    assert_eq!((&opencode["liveReceivers"], &opencode["liveReceiverSessions"]), (&json!(1), &json!(["o1"])));
    // Without --claude-home the list is empty and the text output has only the default Claude line.
    assert_eq!(f.report()["claudeHomes"], json!([]));
    let text = f.run(&["status"]).passed().out;
    let claude_lines = |text: &str| -> Vec<String> {
        text.lines().filter(|line| line.starts_with("Claude ")).map(str::to_owned).collect()
    };
    let default = format!("Claude {}: skill ok (current); version claude 2.1.224", f.claude);
    assert_eq!(claude_lines(&text), [&*default]);
    let extra_text = f.run(&["status", "--claude-home", &extra]).passed().out;
    let line = format!("Claude {extra}: skill missing");
    assert_eq!(claude_lines(&extra_text), [&*default, &line]);
    assert_eq!(extra_text.replace(&format!("{line}\n"), ""), text);
    let with_break = format!("{extra}\n");
    for args in [
        &["status", "--claude-home", "relative"][..],
        &["status", "--claude-home"],
        &["status", "--json", "--claude-home", "--json"],
        &["status", "--claude-home", &with_break],
    ] {
        let refused = f.run(args).refused("");
        let usage = "ASB Bridge failed: Use: asb bridge status [--json] [--claude-home <path> ...]\n";
        assert!(refused.err.starts_with(usage), "{}", refused.err);
    }
}

/// agy with its made-up config and a stand-in that changes it.
struct Agy {
    f: Fixture,
    config: String,
    folder: String,
    bundle: String,
    source: String,
}

impl Agy {
    fn new() -> Self {
        let f = Fixture::new();
        fs::remove_file(format!("{}/bun", f.bin)).unwrap();
        fs::create_dir(f.at("run")).unwrap();
        let config = f.at("home/.gemini/config/mcp_config.json");
        let source =
            json!({ "mcpServers": { "fixture": { "command": "/somewhere", "secret": "never-print-this-value" } } })
                .to_string();
        write_with_mode(&config, &source, 0o600);
        let folder = f.at("home/.local/share/asb-bridge/agy");
        Self { bundle: format!("{folder}/agy.js"), folder, config, source, f }
    }

    fn add_program(&self) {
        let without_entry = self.source.replace('\'', "");
        let with_entry = without_entry.replace("}}}", "},\"asb-bridge\":{\"command\":\"%s\",\"args\":[\"%s\"]}}}");
        let body = format!(
            "[ \"$AGY_CLI_DISABLE_AUTO_UPDATE\" = 1 ] || exit 4\ncase \"$1 $2 $3\" in\n\
             'mcp add asb-bridge') [ $# = 5 ] || exit 3; printf '{with_entry}' \"$4\" \"$5\" > '{0}';;\n\
             'mcp remove asb-bridge') printf '%s' '{without_entry}' > '{0}';;\n\
             'mcp list ') sed -n 's/.*\"asb-bridge\":{{\"command\":\"\\([^\"]*\\)\".*/asb-bridge  stdio  enabled  \\1/p' '{0}';;\n\
             *) exit 2;;\nesac\n",
            self.config
        );
        self.f.program("agy", &body);
    }

    fn add_hook(&self) {
        let hooks = js::stringify(&json!({ "asb": agy_hook_entry("/synthetic/asb", Platform::Linux).to_value() }));
        write(self.f.at("home/.gemini/config/hooks.json"), hooks);
    }

    fn calls(&self) -> Vec<String> {
        let calls = self.f.calls().into_iter().filter(|line| line.starts_with("agy|"));
        calls.map(|line| line.rsplit('|').next().unwrap().to_owned()).collect()
    }
}

/// 1.26.0 also refused an install without Bun here.
#[test]
fn agy_install_refuses_missing_agy_and_hook_without_writes() {
    let agy = Agy::new();
    for message in ["ASB Bridge needs agy on PATH.", "Install the ASB agy hook first: asb agent agy-hook install."] {
        let refused = agy.f.run(&["install", "--agy"]).refused(message);
        assert_eq!(refused.err.lines().count(), 1);
        assert_eq!(read(&agy.config), agy.source);
        assert!(!Path::new(&agy.folder).exists() && agy.f.copies().is_empty());
        assert!(!Path::new(&format!("{}.asb-backup", agy.config)).exists());
        agy.add_program();
    }
}

#[test]
fn agy_install_backs_up_once_records_the_digest_and_uses_only_the_agy_cli_to_edit_config() {
    let agy = Agy::new();
    let f = &agy.f;
    agy.add_program();
    agy.add_hook();
    let backup = format!("{}.asb-backup", agy.config);
    for _ in 0..2 {
        let before = sha256_hex(read(&agy.config).as_bytes());
        let out = f.run(&["install", "--agy"]).passed().out;
        let after = sha256_hex(read(&agy.config).as_bytes());
        let lines: Vec<_> = out.lines().collect();
        assert!(lines[0].starts_with("agy MCP before: keys [") && lines[0].ends_with(&format!("; sha256 {before}")));
        assert_eq!(lines[1], format!("agy MCP after: keys [\"asb-bridge\",\"fixture\"]; sha256 {after}"));
        assert!(!out.contains("never-print-this-value"));
        assert_eq!((read(&backup), mode_of(&backup)), (agy.source.clone(), 0o600));
    }
    let owner = read_json(format!("{}/.asb-bridge.json", agy.folder));
    assert_eq!(
        owner,
        json!({ "owner": "asb-bridge", "files": { "agy.js": sha256_hex(read(&agy.bundle).as_bytes()) } })
    );
    assert_eq!(read_json(&agy.config)["mcpServers"]["asb-bridge"]["command"], f.copy());
    let report = f.report()["agy"].clone();
    for (name, value) in [
        ("detected", json!(true)),
        ("bun", json!(true)),
        ("hook", json!("installed")),
        ("files", json!("ok")),
        ("registered", json!(true)),
        ("enabled", json!(true)),
        ("versionMatches", json!(true)),
        ("version", json!(version())),
    ] {
        assert_eq!(report[name], value, "{name}");
    }
    write(&agy.bundle, "changed");
    assert_eq!(f.report()["agy"]["files"], "modified");
    let mut config = read_json(&agy.config);
    config["mcpServers"]["asb-bridge"]["args"] = json!(["/foreign/agy.js"]);
    write(&agy.config, config.to_string());
    assert_eq!(f.report()["agy"]["registered"], false);
    config["mcpServers"]["asb-bridge"]["args"] = json!([agy.bundle]);
    write(&agy.config, config.to_string());
    let mailbox = f.at("run/asb-agy-mailbox");
    write(format!("{mailbox}/test.msg"), "fixture");
    chmod(&mailbox, 0o700);
    f.run(&["uninstall", "--agy", "--force"]).passed();
    assert!(!Path::new(&agy.folder).exists() && !Path::new(&mailbox).exists() && f.copies().is_empty());
    assert_eq!(read(&agy.config), agy.source);
    let add = format!("mcp add asb-bridge {} {}", f.copy(), agy.bundle);
    assert_eq!(agy.calls(), [&*add, &add, "mcp list", "mcp list", "mcp list", "mcp remove asb-bridge"]);
}

#[test]
fn agy_status_reports_both_versions_for_an_older_intact_bundle() {
    let agy = Agy::new();
    agy.add_program();
    agy.add_hook();
    let old = "var manifest={name:\"asb-bridge\",version:\"0.11.2\",private:!0};";
    write(&agy.bundle, old);
    let record = json!({ "owner": "asb-bridge", "files": { "agy.js": sha256_hex(old.as_bytes()) } });
    write(format!("{}/.asb-bridge.json", agy.folder), record.to_string());
    let server = json!({ "command": format!("{}/bun", agy.f.bin), "args": [agy.bundle] });
    write(&agy.config, json!({ "mcpServers": { "asb-bridge": server } }).to_string());
    let out = agy.f.run(&["status"]).passed().out;
    let line = format!("agy: update needed (installed 0.11.2, package {})", version());
    assert!(out.lines().any(|found| found == line), "{out}");
    let report = agy.f.report()["agy"].clone();
    assert_eq!((&report["files"], &report["versionMatches"]), (&json!("ok"), &json!(false)));
    assert_eq!((&report["version"], &report["expectedVersion"]), (&json!("0.11.2"), &json!(version())));
    // This entry of 1.x starts Bun, and PATH has none.
    assert_eq!(report["bun"], false);
}

/// `statusAgy` and `statusMcode` have the default `null` for a package with no version.
#[test]
fn a_package_with_no_version_gives_null_for_agy_and_mcode() {
    let agy = Agy::new();
    agy.add_program();
    let old = "no version";
    write(&agy.bundle, old);
    let record = json!({ "owner": "asb-bridge", "files": { "agy.js": sha256_hex(old.as_bytes()) } });
    write(format!("{}/.asb-bridge.json", agy.folder), record.to_string());
    write(format!("{}/bridge/dist/agy.js", agy.f.root), "no version here too");
    for manifest in ["{}", "5", "\"a\"", "[]"] {
        write(format!("{}/bridge/.codex-plugin/plugin.json", agy.f.root), manifest);
        let report = agy.f.report();
        for name in ["agy", "mcode"] {
            assert_eq!(report[name].get("expectedVersion"), Some(&Value::Null), "{name} {manifest}");
        }
        for part in [&report["opencode"], &report["codex"][0]["plugin"]] {
            assert!(part.is_object() && part.get("expectedVersion").is_none(), "{manifest}");
        }
        let out = agy.f.run(&["status"]).passed().out;
        assert!(out.contains("\nagy: update needed (installed unknown, package null)\n"), "{out}");
    }
}

/// The files of the user in the folders of ASB, and in a folder that a link names, stay. 1.26.0 has no such folder.
#[test]
fn uninstall_pi_deletes_no_file_of_the_user_next_to_the_private_copies() {
    let f = Fixture::new();
    let tool = f.at("home/.local/share/asb-bridge/bin/my-tool");
    write(&tool, "mine");
    f.run(&["uninstall", "--pi"]).passed();
    assert_eq!(read(&tool), "mine");
    f.run(&["install", "--pi"]).passed();
    f.run(&["uninstall", "--pi"]).passed();
    assert_eq!((read(&tool), f.copies()), ("mine".into(), vec!["my-tool".to_owned()]));

    fs::remove_dir_all(f.at("home/.local/share/asb-bridge")).unwrap();
    let script = f.at("mine/bin/backup.sh");
    write(&script, "mine");
    let copy = f.at("mine/bin/1.0.0-0123456789ab/asb");
    write(&copy, "mine");
    write(f.at("mine/bin/entries.json"), "{\"schema\":1,\"files\":[],\"given\":{}}");
    symlink(f.at("mine"), f.at("home/.local/share/asb-bridge")).unwrap();
    let before = snapshot(&f.at("mine"));
    f.run(&["uninstall", "--pi"]).passed();
    f.run(&["install", "--pi"]).refused("ASB will not write through a linked or non-directory path: ");
    assert_eq!(snapshot(&f.at("mine")), before);
    assert!(!Path::new(&f.at("home/.pi/agent/extensions/asb-bridge")).exists());
}

/// agy and mcode with the hooks of ASB, ready for an install.
fn agy_and_mcode() -> Agy {
    let agy = Agy::new();
    agy.add_program();
    agy.add_hook();
    let data = agy.f.at("home/.minimax");
    fs::create_dir(&data).unwrap();
    let hooks = format!("{data}/hooks.json");
    let result = change_mcode_hook(HookAction::Install, &hooks, "/synthetic/asb", Platform::Linux, &|_| Ok(()));
    assert_eq!(result, "installed");
    agy
}

/// The program that the entry in this MCP file starts.
fn started(mcp_file: &str) -> String {
    read_json(mcp_file)["mcpServers"]["asb-bridge"]["command"].as_str().unwrap().to_owned()
}

/// Another version of agy can keep its MCP config in another file, and the known file can still have an old entry. 1.26.0 gave agy the path of Bun, which stays.
#[test]
fn the_program_of_an_agy_that_writes_another_file_stays_until_the_uninstall_of_agy() {
    for has_old_entry in [false, true] {
        let mut agy = agy_and_mcode();
        if has_old_entry {
            let old = json!({ "mcpServers": { "asb-bridge": { "command": "/gone/bun", "args": [agy.bundle] } } });
            write(&agy.config, old.to_string());
        }
        let known = std::mem::replace(&mut agy.config, agy.f.at("home/.gemini/other.json"));
        agy.add_program();
        let f = &agy.f;
        f.run(&["install", "--agy"]).passed();
        for args in [["install", "--pi"], ["uninstall", "--pi"], ["install", "--mcode"], ["uninstall", "--mcode"]] {
            f.run(&args).passed();
            assert_eq!(read(started(&agy.config)), "made-up asb\n", "{args:?}");
        }
        // An update gives agy the new copy, and the old one goes.
        write_with_mode(format!("{}/bin/asb", f.root), "new asb\n", 0o755);
        f.run(&["install", "--agy"]).passed();
        assert_eq!((read(started(&agy.config)), f.copies().len()), ("new asb\n".into(), 1));
        f.run(&["uninstall", "--agy"]).passed();
        assert!(!Path::new(&f.at("home/.local/share/asb-bridge/bin")).exists());
        assert_eq!(read(&known).contains("/gone/bun"), has_old_entry);
    }
}

#[test]
fn a_damaged_list_of_the_app_files_deletes_no_program_of_another_app() {
    let agy = agy_and_mcode();
    let f = &agy.f;
    let list = f.at("home/.local/share/asb-bridge/bin/entries.json");
    let mcp = f.at("home/.minimax/mcp.json");
    let whole = "{\"schema\":1,\"files\":[],\"given\":{}}";
    for damage in
        [Some(""), Some("{\"schema\""), Some("\0\0\0"), Some("{}"), Some("{\"files\":\"x\"}"), Some(whole), None]
    {
        for is_installed in [false, true] {
            f.run(&["install", "--agy", "--mcode"]).passed();
            let _ = fs::remove_file(&list);
            if let Some(text) = damage {
                write(&list, text);
            }
            if is_installed {
                f.run(&["install", "--pi"]).passed();
            }
            f.run(&["uninstall", "--pi"]).passed();
            for program in [started(&agy.config), started(&mcp)] {
                assert_eq!(read(program), "made-up asb\n", "{damage:?}");
            }
        }
    }
    let _ = fs::remove_file(&list);
    fs::create_dir(&list).unwrap();
    f.run(&["uninstall", "--pi"]).passed();
    assert!(Path::new(&started(&mcp)).exists());
}

#[test]
fn two_commands_at_the_same_time_keep_the_program_of_each_app() {
    for other in [&["uninstall", "--mcode"][..], &["install", "--pi"]] {
        let agy = agy_and_mcode();
        let f = &agy.f;
        f.run(&["install", "--mcode"]).passed();
        // agy writes its config some time after ASB made the copy. The stand-in says when it runs.
        let program = format!("{}/agy", f.bin);
        let wait = format!("if [ \"$2\" = add ]; then : > '{}'; sleep 0.4; fi\ncase \"$1", f.at("adds"));
        write_with_mode(&program, read(&program).replacen("case \"$1", &wait, 1), 0o755);
        std::thread::scope(|scope| {
            let install = scope.spawn(|| f.run(&["install", "--agy"]).passed());
            for _ in 0..500 {
                if Path::new(&f.at("adds")).exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            f.run(other).passed();
            install.join().unwrap();
        });
        f.run(&["uninstall", "--pi"]).passed();
        assert_eq!(read(started(&agy.config)), "made-up asb\n", "{other:?}");
        f.run(&["uninstall", "--agy", "--mcode"]).passed();
        assert!(f.copies().is_empty());
    }
}

#[test]
fn a_pipe_in_place_of_an_app_file_does_not_stop_an_uninstall() {
    let agy = agy_and_mcode();
    let f = &agy.f;
    f.run(&["install", "--mcode", "--pi"]).passed();
    let mcp = f.at("home/.minimax/mcp.json");
    fs::remove_file(&mcp).unwrap();
    rustix::fs::mknodat(rustix::fs::CWD, &mcp, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600), 0)
        .unwrap();
    f.run(&["uninstall", "--pi"]).passed();
    assert!(Path::new(&f.copy()).exists() && !Path::new(&f.at("home/.pi/agent/extensions/asb-bridge")).exists());
}

/// 1.26.0 said `false` when the Bun of the entry was gone.
#[test]
fn an_entry_without_its_program_cannot_start() {
    let agy = agy_and_mcode();
    let f = &agy.f;
    let can_start = || {
        let report = f.report();
        ["agy", "mcode", "pi"].map(|name| report[name]["bun"].as_bool().unwrap())
    };
    // Bun is not on PATH, and nothing needs it.
    assert_eq!(can_start(), [true, true, false]);
    f.run(&["install", "--agy", "--mcode", "--pi"]).passed();
    assert_eq!(can_start(), [true; 3]);
    fs::remove_file(f.copy()).unwrap();
    assert_eq!(can_start(), [false; 3]);
    f.run(&["install", "--agy", "--mcode", "--pi"]).passed();
    assert_eq!(can_start(), [true; 3]);
}

#[test]
fn agy_install_accepts_empty_or_whitespace_only_config_and_keeps_its_exact_backup_and_digest() {
    for text in ["", " \n\t"] {
        let agy = Agy::new();
        write(&agy.config, text);
        agy.add_program();
        agy.add_hook();
        let out = agy.f.run(&["install", "--agy"]).passed().out;
        assert!(
            out.lines().any(|line| line == format!("agy MCP before: keys []; sha256 {}", sha256_hex(text.as_bytes())))
        );
        let backup = format!("{}.asb-backup", agy.config);
        assert_eq!((read(&backup), mode_of(&backup)), (text.to_owned(), 0o600));
        let report = agy.f.report()["agy"].clone();
        for name in ["registered", "enabled", "versionMatches"] {
            assert_eq!(report[name], true, "{name}");
        }
        assert_eq!(agy.calls(), [&*format!("mcp add asb-bridge {} {}", agy.f.copy(), agy.bundle), "mcp list"]);
    }
}

#[test]
fn asb_bridge_install_status_and_uninstall_mcode_work_on_windows_with_the_windows_hook() {
    let mut f = Fixture::new();
    f.platform = Platform::Windows;
    let (local, data) = (f.at("home/AppData/Local"), f.at("home/.minimax"));
    for folder in [&local, &data] {
        fs::create_dir_all(folder).unwrap();
    }
    write(format!("{}/mcode.cmd", f.bin), "");
    f.env = [
        ("Path", f.bin.clone()),
        ("PATHEXT", ".COM;.EXE;.BAT;.CMD".into()),
        ("USERPROFILE", f.home.clone()),
        ("LOCALAPPDATA", local.clone()),
        ("HOME", f.home.clone()),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into_iter()
    .collect();
    f.run(&["install", "--mcode"]).refused("Install the ASB mcode hook first");
    let hooks = format!("{data}/hooks.json");
    let launcher = r"C:\made-up\asb.cmd";
    assert_eq!(change_mcode_hook(HookAction::Install, &hooks, launcher, Platform::Windows, &|_| Ok(())), "installed");
    let folder = format!("{local}/asb/asb-bridge/mcode");
    let installed = format!("MiniMax Code {folder}: installed; start a new mcode session\n{UPGRADE_STEP}\n");
    assert_eq!(f.run(&["install", "--mcode"]).passed().out, installed);
    let entry = read_json(format!("{data}/mcp.json"))["mcpServers"]["asb-bridge"].clone();
    let copy = entry["command"].as_str().unwrap();
    assert!(copy.starts_with(&format!("{local}/asb/asb-bridge/bin/{}-", version())), "{copy}");
    assert_eq!(read(copy), "made-up asb\n");
    assert_eq!(entry, json!({ "command": copy, "args": [format!("{folder}/mcode.js")], "env": {} }));
    assert_eq!(fs::read(format!("{folder}/mcode.js")).unwrap(), repository("bridge/dist/mcode.js"));
    // The Bridge types a message with the console helper next to its bundle.
    assert_eq!(
        fs::read(format!("{folder}/asb-console-input.ps1")).unwrap(),
        repository("scripts/asb-console-input.ps1")
    );
    let report = f.run(&["status", "--json"]).passed().json()["mcode"].clone();
    let wanted = json!({ "detected": true, "bun": true, "hook": "installed", "files": "ok", "registered": true, "foreign": false,
        "expectedVersion": version(), "versionMatches": true, "liveReceivers": 0, "liveReceiverSessions": [] });
    assert_eq!(report, wanted);
    // A second install (an update) reads the mcp.json that the first one wrote.
    assert_eq!(f.run(&["install", "--mcode"]).passed().out, installed);
    f.run(&["uninstall", "--mcode"]).passed();
    assert_eq!(read_json(format!("{data}/mcp.json")), json!({ "mcpServers": {} }));
    assert!(read_dir_sorted(format!("{local}/asb/asb-bridge")).unwrap().is_empty());
    f.platform = Platform::MacOs;
    f.run(&["install", "--mcode"]).refused("ASB Bridge for mcode needs Linux or Windows.");
}

#[test]
fn install_pi_writes_only_extensions_asb_bridge_refuses_a_changed_folder_and_uninstall_removes_only_that_folder() {
    let f = Fixture::new();
    let agent = f.at("home/.pi/agent");
    let folder = format!("{agent}/extensions/asb-bridge");
    // The owner's own extension and settings in the same agent folder must not change.
    write(format!("{agent}/extensions/rtk.ts"), "export default function () {}\n");
    write(format!("{agent}/settings.json"), "{\"theme\":\"dark\"}\n");
    let before = snapshot(&f.home);
    f.run(&["install", "--pi"]).passed();
    let after = without(snapshot(&f.home), &[".local"]);
    let mut added: Vec<_> = after.keys().filter(|file| !before.contains_key(*file)).cloned().collect();
    added.retain(|file| file != ".pi/agent/extensions/asb-bridge");
    let names = [".asb-bridge.json", "asb-bridge.json", "host.js", "index.js", "package.json"];
    assert_eq!(added, names.map(|name| format!(".pi/agent/extensions/asb-bridge/{name}")));
    assert!(before.iter().all(|(file, content)| after.get(file) == Some(content)));
    assert_eq!(mode_of(&folder), 0o700);
    for name in names {
        assert_eq!(mode_of(format!("{folder}/{name}")), 0o600, "{name}");
    }
    assert_eq!(fs::read(format!("{folder}/index.js")).unwrap(), repository("bridge/dist/pi.js"));
    assert_eq!(fs::read(format!("{folder}/host.js")).unwrap(), repository("bridge/dist/pi-host.js"));
    let package = json!({ "name": "asb-bridge", "version": version(), "type": "module" });
    assert_eq!(read_json(format!("{folder}/package.json")), package);
    let settings = json!({ "schema": 1, "claudeConfigDir": f.claude, "stateDir": f.at("home/.local/state/asb-bridge/pi"), "bun": f.copy() });
    assert_eq!(read_json(format!("{folder}/asb-bridge.json")), settings);
    // Status: no pi on PATH here, the extension is current. A second install changes nothing.
    let status = json!({ "detected": false, "bun": true, "directory": folder, "extension": "current", "version": version(),
        "liveReceivers": 0, "liveReceiverSessions": [] });
    assert_eq!(f.report()["pi"], status);
    let installed = snapshot(&f.home);
    let folder_id = fs::metadata(&folder).unwrap().ino();
    let line = format!("Pi {folder}: unchanged {}; start new Pi sessions to use it\n{UPGRADE_STEP}\n", version());
    assert_eq!(f.run(&["install", "--pi"]).passed().out, line);
    assert_eq!((snapshot(&f.home), fs::metadata(&folder).unwrap().ino()), (installed, folder_id));
    // A changed folder: modified, and no change without --force.
    write(format!("{folder}/host.js"), "changed");
    assert_eq!(f.report()["pi"]["extension"], "modified");
    for command in ["install", "uninstall"] {
        f.run(&[command, "--pi"]).refused("will not change a modified bridge skill");
    }
    f.run(&["install", "--pi", "--force"]).passed();
    assert_eq!(f.report()["pi"]["extension"], "current");
    // Another ASB Bridge build: old.
    let mut record = read_json(format!("{folder}/.asb-bridge.json"));
    record["files"]["host.js"] = sha256_hex(b"older build").into();
    write(format!("{folder}/.asb-bridge.json"), record.to_string());
    write(format!("{folder}/host.js"), "older build");
    assert_eq!(f.report()["pi"]["extension"], "old");
    f.run(&["uninstall", "--pi"]).passed();
    assert_eq!(without(snapshot(&f.home), &[".local"]), before);
    assert!(f.copies().is_empty());
    assert_eq!(read_dir_sorted(format!("{agent}/extensions")).unwrap(), ["rtk.ts"]);
}

/// The line of 1.26.0 also names Bun. The extension of 2.0.0 does not start it.
#[test]
fn the_doctor_line_names_the_extension_state_and_is_absent_without_pi_and_the_extension() {
    let mut f = Fixture::new();
    f.env.insert("PATH".into(), f.bin.clone());
    let line = |f: &Fixture| f.with(pi_doctor).unwrap().map(|row| (row.id, row.level, row.text));
    let row = |level: &'static str, text: &str| Some(("pi", level, text.to_owned()));
    assert_eq!(line(&f), None);
    f.program("pi", "exit 1\n");
    assert_eq!(line(&f), row("info", "Pi extension: missing"));
    f.run(&["install", "--pi"]).passed();
    assert_eq!(line(&f), row("ok", "Pi extension: current"));
    f.env.insert("PATH".into(), "/nonexistent".into());
    assert_eq!(line(&f), row("ok", "Pi extension: current"));
    f.env.insert("PATH".into(), f.bin.clone());
    let folder = f.at("home/.pi/agent/extensions/asb-bridge");
    write(format!("{folder}/index.js"), "changed");
    assert_eq!(line(&f), row("warn", "Pi extension: modified"));
    f.run(&["install", "--pi", "--force"]).passed();
    fs::remove_file(f.copy()).unwrap();
    assert_eq!(line(&f), row("warn", "Pi extension: current; ASB helper: not found"));
    // The extension of 1.x starts Bun.
    let mut settings = read_json(format!("{folder}/asb-bridge.json"));
    settings.as_object_mut().unwrap().remove("bun");
    let text = settings.to_string();
    write(format!("{folder}/asb-bridge.json"), &text);
    let mut record = read_json(format!("{folder}/.asb-bridge.json"));
    record["files"]["asb-bridge.json"] = sha256_hex(text.as_bytes()).into();
    write(format!("{folder}/.asb-bridge.json"), record.to_string());
    assert_eq!(line(&f), row("ok", "Pi extension: current; Bun: found"));
    fs::remove_file(format!("{}/bun", f.bin)).unwrap();
    assert_eq!(line(&f), row("warn", "Pi extension: current; Bun: not found"));
}

/// The question of `asb doctor` and the feature list: does an app of this user need Bun?
#[test]
fn an_entry_of_1_x_starts_bun_and_an_install_ends_that() {
    let agy = Agy::new();
    let f = &agy.f;
    let starts_bun = || f.with(installed_copy_starts_bun).unwrap();
    assert!(!starts_bun());
    f.old_plugin(&f.codex);
    assert!(starts_bun());
    write(format!("{}/plugins/cache/asb/asb-bridge/0.16.0/.mcp.json", f.codex), repository("bridge/.mcp.json"));
    assert!(!starts_bun());
    agy.add_program();
    agy.add_hook();
    write(
        &agy.config,
        json!({ "mcpServers": { "asb-bridge": { "command": "/x/bun", "args": [agy.bundle] } } }).to_string(),
    );
    assert!(starts_bun());
    f.run(&["install", "--agy"]).passed();
    assert!(!starts_bun());
    let mcp = f.at("home/.minimax/mcp.json");
    write(&mcp, json!({ "mcpServers": { "asb-bridge": { "command": r"C:\x\Bun.exe" } } }).to_string());
    assert!(starts_bun());
    fs::remove_file(mcp).unwrap();
    f.run(&["install", "--pi"]).passed();
    assert!(!starts_bun());
    write(f.at("home/.pi/agent/extensions/asb-bridge/asb-bridge.json"), "{\"schema\":1}");
    assert!(starts_bun());
}

/// A made-up Codex 0.180.0. It copies the plugin of its marketplace into its cache and refuses a second source. The user trusts the hooks for the files
/// that are there, and another file takes the trust away.
struct Codex {
    f: Fixture,
    cache: String,
}

impl Codex {
    /// ASB is installed, and the user trusts the hooks.
    fn new() -> Self {
        let f = Fixture::new();
        f.program(
            "codex",
            r#"cd "$CODEX_HOME" || exit 1
case "$*" in
'plugin marketplace add '*)
  if [ -e parts/1 ] && ! grep -qxF "source = \"$4\"" parts/1; then echo 'Error: asb has another source' >&2; exit 1; fi
  mkdir -p parts; printf '[marketplaces.asb]\nsource_type = "local"\nsource = "%s"\n' "$4" > parts/1;;
'plugin marketplace remove asb') rm parts/1;;
'plugin add asb-bridge@asb')
  source=$(sed -n 's/^source = "\(.*\)"$/\1/p' parts/1)
  version=$(sed -n 's/.*"version": *"\([^"]*\)".*/\1/p' "$source/bridge/.codex-plugin/plugin.json")
  mkdir -p plugins/cache/asb; chmod -R u+rwX plugins/cache/asb
  rm -rf plugins/cache/asb/asb-bridge; mkdir plugins/cache/asb/asb-bridge
  cp -r "$source/bridge/." "plugins/cache/asb/asb-bridge/$version"
  printf '[plugins."asb-bridge@asb"]\nenabled = true\n' > parts/2;;
*) exit 0;;
esac
cat parts/* > config.toml
"#,
        );
        let codex = Self { cache: format!("{}/plugins/cache/asb/asb-bridge", f.codex), f };
        assert_eq!(codex.install(&[]), codex.f.install_calls(&codex.f.codex));
        let hook = |event: &str| {
            format!(
                "[hooks.state.\"asb-bridge@asb:hooks/hooks.json:{event}:0:0\"]\ntrusted_hash = \"{}\"\n",
                codex.hash()
            )
        };
        write(format!("{}/parts/3", codex.f.codex), hook("session_start") + &hook("session_end"));
        codex.write_config();
        assert!(codex.trusts_hooks());
        codex
    }

    fn write_config(&self) {
        let part = |name: u8| read(format!("{}/parts/{name}", self.f.codex));
        write(format!("{}/config.toml", self.f.codex), [1, 2, 3].map(part).concat());
    }

    fn hash(&self) -> String {
        sha256_hex(json!(snapshot(&self.cache)).to_string().as_bytes())
    }

    fn trusts_hooks(&self) -> bool {
        let report = self.f.codex_report(&self.f.codex);
        assert_eq!(report["plugin"]["enabled"], true);
        assert_eq!(report["marketplace"]["source"], self.f.root);
        read(format!("{}/config.toml", self.f.codex)).matches(&self.hash()).count() == 2
    }

    /// The calls of an install. The user sees the same lines each time, and the skill is current.
    fn install(&self, more: &[&str]) -> Vec<String> {
        let f = &self.f;
        f.calls();
        let result = f.run(&[&["install", "--codex-home", &f.codex], more].concat()).passed();
        let guide = "Use $bridge in Codex when you want the usage guide.";
        let lines = format!("Codex {}: installed\n{CODEX_STEP}\n{guide}\n{UPGRADE_STEP}\n", f.codex);
        assert_eq!((result.out, result.err), (lines, String::new()));
        let calls = f.calls();
        assert_eq!(f.codex_report(&f.codex)["skillCurrent"], true);
        calls
    }

    /// The next release of ASB, with the same Bridge version and a new program.
    fn update_asb(&mut self) {
        let root = format!("{}-next", self.f.root);
        copy_tree(&self.f.root, &root);
        for program in ["bin/asb", "bridge/bin/asb"] {
            write_with_mode(format!("{root}/{program}"), format!("asb of {root}\n"), 0o755);
        }
        self.f.root = root;
    }

    /// The calls of an install with another marketplace.
    fn all_calls(&self) -> Vec<String> {
        let mut calls = vec![format!("codex|{}|plugin marketplace remove asb", self.f.codex)];
        calls.extend(self.f.install_calls(&self.f.codex));
        calls
    }
}

/// D-105 (c): `bridge/bin/asb` is new in each build of ASB, and Codex takes away the trust of the hooks for each new file of its cache.
#[test]
fn an_install_after_an_asb_update_with_the_same_bridge_keeps_the_trust_of_the_codex_hooks() {
    let mut codex = Codex::new();
    let old = codex.f.root.clone();
    codex.update_asb();
    let report = codex.f.codex_report(&codex.f.codex);
    assert_eq!((&report["plugin"]["versionMatches"], &report["skillCurrent"]), (&json!(true), &json!(true)));
    assert_eq!(codex.install(&[]), codex.all_calls()[..2]);
    fs::remove_dir_all(old).unwrap();
    assert!(codex.trusts_hooks());

    // The same package again, also when only the text of the skill is old: then the Update button of the board runs this command.
    assert!(codex.install(&[]).is_empty());
    make_outdated(&format!("{}/skills/bridge", codex.f.codex));
    assert!(codex.install(&[]).is_empty());
    assert!(codex.trusts_hooks());

    // Another file of the plugin is new.
    codex.update_asb();
    let hooks = format!("{}/bridge/hooks/hooks.json", codex.f.root);
    write(&hooks, read(&hooks) + "\n");
    assert_eq!(codex.install(&[]), codex.all_calls());
    assert!(!codex.trusts_hooks());
    assert!(codex.install(&[]).is_empty());

    // A new Bridge version.
    let manifest = format!("{}/bridge/.codex-plugin/plugin.json", codex.f.root);
    write(&manifest, read(&manifest).replace(&version(), "99.0.0"));
    assert_eq!(codex.f.codex_report(&codex.f.codex)["plugin"]["versionMatches"], false);
    assert_eq!(codex.install(&[]), codex.f.install_calls(&codex.f.codex));
    assert_eq!(codex.f.codex_report(&codex.f.codex)["plugin"]["versionMatches"], true);
}

/// A change to the cached plugin, or to the config of Codex.
type Damage = fn(&Codex, plugin: &str);

#[test]
fn a_codex_install_with_force_or_with_any_difference_makes_all_calls() {
    let codex = Codex::new();
    let all = codex.f.install_calls(&codex.f.codex);
    assert_eq!(codex.install(&["--force"]), all);
    let damages: [(&str, Damage); 14] = [
        ("an extra file", |_, plugin| write(format!("{plugin}/extra.txt"), "x")),
        ("an extra folder", |_, plugin| fs::create_dir(format!("{plugin}/extra")).unwrap()),
        ("a missing file", |_, plugin| fs::remove_file(format!("{plugin}/dist/pi.js")).unwrap()),
        ("a missing program", |_, plugin| fs::remove_file(format!("{plugin}/bin/asb")).unwrap()),
        ("a shut file", |_, plugin| chmod(format!("{plugin}/dist/pi.js"), 0)),
        ("a shut folder", |_, plugin| chmod(format!("{plugin}/bin"), 0o600)),
        ("other bytes", |_, plugin| {
            let file = format!("{plugin}/.mcp.json");
            write(&file, read(&file).replace("codex-mcp", "codex-mcq"));
        }),
        ("a longer file", |_, plugin| {
            let file = fs::File::options().write(true).open(format!("{plugin}/dist/pi.js")).unwrap();
            file.set_len(1 << 40).unwrap();
        }),
        ("a pipe", |_, plugin| {
            let file = format!("{plugin}/dist/pi.js");
            fs::remove_file(&file).unwrap();
            assert!(Command::new("mkfifo").arg(file).status().unwrap().success());
        }),
        ("a link to the same bytes", |codex, plugin| {
            let file = format!("{plugin}/dist/pi.js");
            fs::remove_file(&file).unwrap();
            symlink(format!("{}/bridge/dist/pi.js", codex.f.root), file).unwrap();
        }),
        ("a linked folder", |codex, plugin| {
            fs::remove_dir_all(plugin).unwrap();
            symlink(format!("{}/bridge", codex.f.root), plugin).unwrap();
        }),
        ("a newer version", |_, plugin| {
            fs::create_dir(format!("{}/99.0.0", Path::new(plugin).parent().unwrap().display())).unwrap();
        }),
        ("a disabled plugin", |codex, _| {
            write(format!("{}/parts/2", codex.f.codex), "[plugins.\"asb-bridge@asb\"]\nenabled = false\n");
            codex.write_config();
        }),
        ("no marketplace", |codex, _| {
            write(format!("{}/parts/1", codex.f.codex), "");
            codex.write_config();
            fs::remove_file(format!("{}/parts/1", codex.f.codex)).unwrap();
        }),
    ];
    let plugin = format!("{}/{}", codex.cache, version());
    for (name, damage) in damages {
        assert!(codex.install(&[]).is_empty(), "before {name}");
        damage(&codex, &plugin);
        assert_eq!(codex.install(&[]), all, "{name}");
    }
    // No package of ASB has such a file, so it is not read to its end.
    write(format!("{}/bridge/dist/large.js", codex.f.root), vec![b'x'; (4 << 20) + 1]);
    for _ in 0..2 {
        assert_eq!(codex.install(&[]), all);
    }
}

/// The other test of `manifest.test.ts`, for the versions, is in `asb-bridge`.
#[test]
fn the_plugin_manifest_and_the_marketplace_agree_on_the_name() {
    let manifest = repository_json("bridge/.codex-plugin/plugin.json");
    assert_eq!((&manifest["name"], &manifest["version"]), (&json!("asb-bridge"), &json!(version())));
    let marketplace = repository_json(".agents/plugins/marketplace.json");
    let plugins = marketplace["plugins"].as_array().unwrap();
    assert!(plugins.iter().any(|plugin| plugin["name"] == manifest["name"]));
    let folder = plugins[0]["source"]["path"].as_str().unwrap();
    assert!(Path::new(REPOSITORY).join(folder).join(".codex-plugin/plugin.json").exists());
}

#[test]
fn the_codex_plugin_starts_the_program_in_its_own_folder() {
    let mcp = repository_json("bridge/.mcp.json");
    let server = &mcp["mcpServers"]["asb_bridge"];
    assert_eq!(server["command"], format!("./{}", "bin/asb"));
    assert_eq!(server["args"], json!([asb_bridge::codex_hook::CODEX_MCP_COMMAND]));
    assert_eq!((&server["cwd"], &server["required"]), (&json!("."), &json!(true)));
    let variables = server["env_vars"].as_array().unwrap();
    assert!(variables.contains(&json!("XDG_RUNTIME_DIR")) && variables.contains(&json!("LOCALAPPDATA")));
    let hooks = repository_json("bridge/hooks/hooks.json");
    let start = json!([{ "matcher": "^(startup|resume|clear)$", "hooks": [{ "type": "mcp_tool", "server": "asb_bridge",
        "tool": "session_start", "input": { "cwd": "${cwd}" }, "timeout": 15 }] }]);
    assert_eq!(hooks["hooks"]["SessionStart"], start);
    let word = asb_bridge::codex_hook::CODEX_HOOK_COMMAND;
    let end = json!([{ "hooks": [{ "type": "command", "command": format!("\"${{PLUGIN_ROOT}}/bin/asb\" {word}"),
        "commandWindows": format!("cmd.exe /d /c call \"${{PLUGIN_ROOT}}\\bin\\asb.exe\" {word}"), "timeout": 3 }] }]);
    assert_eq!(hooks["hooks"]["SessionEnd"], end);
}

/// `manifest.test.ts` 20: a checkout has no program of the plugin, so the list of an installed ASB says that it is there.
#[test]
fn the_program_that_the_codex_plugin_names_is_a_file_of_the_release() {
    let mcp = repository_json("bridge/.mcp.json");
    let hooks = repository_json("bridge/hooks/hooks.json");
    let hook = &hooks["hooks"]["SessionEnd"][0]["hooks"][0];
    let own_file = |value: &Value| {
        let command = value.as_str().unwrap().replace('\\', "/");
        let (_, file) = command.split_once("${PLUGIN_ROOT}/").unwrap();
        format!("bridge/{}", file.split_once('"').unwrap().0)
    };
    let server = mcp["mcpServers"]["asb_bridge"]["command"].as_str().unwrap().strip_prefix("./").unwrap();
    let is_released = |system: &str, file: &str| installed_programs(system).any(|program| program == file);
    for system in ["linux-x64", "linux-arm64", "linux-x64-musl"] {
        assert!(is_released(system, &format!("bridge/{server}")) && is_released(system, &own_file(&hook["command"])));
    }
    // Windows adds the end of the name for the MCP server.
    assert!(is_released("win32-x64", &format!("bridge/{server}.exe")));
    assert!(is_released("win32-x64", &own_file(&hook["commandWindows"])));
}

/// The rules of `bridge/test/skills.test.ts`: each key at the head of a skill, so that one more key such as `disable-model-invocation` fails.
fn skill_head(provider: &str) -> BTreeMap<String, String> {
    let text = String::from_utf8(repository(&format!("bridge/agent-skills/{provider}/bridge/SKILL.md"))).unwrap();
    let (head, _) = text.strip_prefix("---\n").unwrap().split_once("\n---\n").unwrap();
    head.lines().map(|line| line.split_once(": ").unwrap()).map(|(key, value)| (key.into(), value.into())).collect()
}

#[track_caller]
fn assert_skill_head(provider: &str, description: &str) {
    let head = [("name", "bridge"), ("description", description)];
    assert_eq!(skill_head(provider), head.map(|(key, value)| (key.to_owned(), value.to_owned())).into());
}

#[test]
fn the_model_can_load_the_claude_skill_and_its_list_entry_is_the_short_description() {
    assert_skill_head(
        "claude",
        "Use for asb: session references, messages to Codex tasks or other machines, and messages to Claude Duet or other connector accounts.",
    );
}

#[test]
fn the_model_can_load_the_codex_skill_and_its_list_entry_is_the_short_description() {
    assert_skill_head(
        "codex",
        "Use for asb: session references, messages to Claude Code or Codex sessions, and messages to Claude Duet or other connector accounts.",
    );
}

#[test]
fn the_model_can_load_the_opencode_skill_and_its_list_entry_is_the_short_description() {
    assert_skill_head(
        "opencode",
        "Use for asb: session references, messages to Codex tasks or other machines, and messages to Claude Duet or other connector accounts.",
    );
}

#[test]
fn codex_allows_implicit_invocation_of_its_skill() {
    let policy = String::from_utf8(repository("bridge/agent-skills/codex/bridge/agents/openai.yaml")).unwrap();
    assert!(policy.contains("  allow_implicit_invocation: true\n") && !policy.contains("false"), "{policy}");
}

/// A byte budget stands in for a token budget: the size of 2026-12-12 and 10 percent.
#[test]
fn each_skill_file_stays_under_its_byte_budget() {
    for (provider, budget) in [("claude", 2057), ("codex", 1936), ("opencode", 1927)] {
        let size = repository(&format!("bridge/agent-skills/{provider}/bridge/SKILL.md")).len();
        assert!(size <= budget, "{provider}: {size}");
    }
}

#[test]
fn the_program_finds_its_package_and_starts_a_bridge_process_by_its_first_argument() {
    let f = Fixture::new();
    let program = f.real_program();
    let run = |program: &str, args: &[&str]| f.run_program(program, args);
    let result = run(&program, &["bridge", "install", "--pi"]).passed();
    assert!(result.out.starts_with("Pi "), "{}", result.out);
    let settings = read_json(f.at("home/.pi/agent/extensions/asb-bridge/asb-bridge.json"));
    let copy = settings["bun"].as_str().unwrap();
    assert_eq!(fs::read(copy).unwrap(), fs::read(&program).unwrap());
    let result = run(&program, &["bridge", "install", "--nothing"]);
    assert!(result.code == 1 && result.err.starts_with("ASB Bridge failed: Use: asb bridge status"), "{}", result.err);
    let result = run(&program, &["bridge", "status", "--json"]).passed();
    assert_eq!(result.json()["pi"]["extension"], "current");

    // Each Bridge process ends when its input ends. The private copy has no package, and needs none.
    let host = f.at("home/.pi/agent/extensions/asb-bridge/host.js");
    for args in [&[&*host][..], &["/x/agy.js"], &["/x/mcode.js"], &["codex-mcp"], &["codex-hook"]] {
        let result = run(copy, args);
        assert!(!result.err.contains("panic") && !result.out.contains("Codex "), "{args:?}: {}", result.err);
    }
}

/// tokio panics when it needs its first thread for a program such as kitty and the system gives none, so the threads start with the process.
#[test]
#[cfg(target_os = "linux")]
fn a_bridge_process_has_its_threads_from_the_start() {
    // A thread that is idle before the next one starts takes its work, so a start can have fewer of them.
    let f = Fixture::new();
    assert!((0..10).any(|_| threads_of_a_bridge_process(&f) >= 4));
}

#[cfg(target_os = "linux")]
fn threads_of_a_bridge_process(f: &Fixture) -> usize {
    let mut command = Command::new(env!("CARGO_BIN_EXE_asb"));
    command.arg(f.at("mcode.js")).env_clear().envs(&f.env);
    command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null());
    let mut process = command.spawn().unwrap();
    let folder = format!("/proc/{}/task", process.id());
    let count = || {
        let threads = read_dir_sorted(&folder).unwrap_or_default().into_iter();
        let name = |thread: String| fs::read_to_string(format!("{folder}/{thread}/comm")).unwrap_or_default();
        threads.map(name).filter(|name| name.starts_with("tokio")).count()
    };
    for _ in 0..100 {
        if count() >= 4 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let threads = count();
    process.kill().unwrap();
    process.wait().unwrap();
    threads
}

/// The real 1.26.0 on the home of a fixture.
fn run_old(f: &Fixture, args: &[&str]) -> Output {
    let base = std::env::var("ASB_BASELINE").expect("ASB_BASELINE is the folder of 1.26.0");
    let options = json!({ "procRoot": f.at("proc"), "platform": "linux" });
    let code = format!(
        "const {{ main }} = await import('file://{base}/scripts/asb-bridge.mjs');\n\
         try {{ process.exitCode = await main(process.argv.slice(1), {options}); }}\n\
         catch (error) {{ console.error('ASB Bridge failed: ' + error.message); process.exitCode = 1; }}"
    );
    let mut command = Command::new("node");
    command.args(["--input-type=module", "-e", &code]).args(args).envs(&f.env);
    let output = command.output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    Output { code: output.status.code().unwrap(), out: text(output.stdout), err: text(output.stderr) }
}

/// What a report says about each installed part, without the versions of the programs.
fn states(report: &Value, codex: &str) -> Value {
    let codex = report["codex"].as_array().unwrap().iter().find(|item| item["home"] == codex).unwrap();
    let (claude, opencode, agy, pi, mcode) =
        (&report["claude"], &report["opencode"], &report["agy"], &report["pi"], &report["mcode"]);
    json!({
        "codex": [codex["plugin"]["installed"], codex["plugin"]["versionMatches"], codex["skill"]],
        "claude": claude["skill"],
        "opencode": [opencode["plugin"], opencode["versionMatches"], opencode["skill"]],
        "agy": [agy["files"], agy["registered"], agy["enabled"], agy["versionMatches"], agy["bun"]],
        "pi": [pi["extension"], pi["bun"]],
        "mcode": [mcode["files"], mcode["registered"], mcode["foreign"], mcode["versionMatches"], mcode["bun"]],
    })
}

/// An update from 1.26.0 and the way back: each version takes the files of the other one for an older or newer copy of ASB, never for one of the user.
#[test]
#[ignore = "needs Node.js and ASB_BASELINE"]
fn each_version_updates_and_removes_the_install_of_the_other_one() {
    let agy = Agy::new();
    let f = &agy.f;
    agy.add_program();
    agy.add_hook();
    f.opencode_program();
    f.program("bun", "echo 1.4.2\n");
    f.program("pi", "exit 1\n");
    f.program(
        "codex",
        "case \"$1 $2\" in\n'plugin add') printf '# Synthetic config\\n[plugins.\"asb-bridge@asb\"]\\nenabled = true\\n' > \"$CODEX_HOME/config.toml\"\n\
         v=$(sed -n 's/.*\"version\": *\"\\([^\"]*\\)\".*/\\1/p' \"$(cat \"$CODEX_HOME/source\")/bridge/.codex-plugin/plugin.json\")\n\
         rm -rf \"$CODEX_HOME/plugins\"; mkdir -p \"$CODEX_HOME/plugins/cache/asb/asb-bridge/$v\"\n\
         cp \"$(cat \"$CODEX_HOME/source\")/bridge/.mcp.json\" \"$CODEX_HOME/plugins/cache/asb/asb-bridge/$v\";;\n\
         'plugin marketplace') if [ \"$3\" = add ]; then printf %s \"$4\" > \"$CODEX_HOME/source\"; else rm -f \"$CODEX_HOME/source\"; fi;;\n\
         'plugin remove') printf '# Synthetic config\\n' > \"$CODEX_HOME/config.toml\"; rm -rf \"$CODEX_HOME/plugins\";;\nesac\n",
    );
    let data = f.at("home/.minimax");
    write(
        format!("{data}/mcp.json"),
        "{\n  \"mcpServers\": {\n    \"mine\": {\n      \"command\": \"/x\"\n    }\n  }\n}\n",
    );
    let hooks = format!("{data}/hooks.json");
    assert_eq!(
        change_mcode_hook(HookAction::Install, &hooks, "/synthetic/asb", Platform::Linux, &|_| Ok(())),
        "installed"
    );
    for (file, text) in [("home/.pi/agent/settings.json", "{}\n"), ("home/.config/opencode/opencode.json", "{}\n")] {
        write(f.at(file), text);
    }
    // This package has another Bridge version.
    for file in ["opencode", "agy", "mcode", "pi", "pi-host"].map(|name| format!("{}/bridge/dist/{name}.js", f.root)) {
        write(&file, read(&file).replace(&version(), "99.0.0") + "\n");
    }
    let manifest = format!("{}/bridge/.codex-plugin/plugin.json", f.root);
    write(&manifest, read(&manifest).replace(&version(), "99.0.0"));
    write(format!("{}/bridge/.mcp.json", f.root), repository("bridge/.mcp.json"));

    let user_files = snapshot(&f.home);
    let targets = ["--codex-home", &f.codex, "--claude", "--opencode", "--agy", "--pi", "--mcode"];
    let command = |word: &'static str| [&[word], &targets[..]].concat();
    let starts_bun = || f.with(installed_copy_starts_bun).unwrap();
    let new_states = || states(&f.report(), &f.codex);
    let old_states = || states(&run_old(f, &["status", "--json"]).passed().json(), &f.codex);
    let current = json!({ "codex": [true, true, "ok"], "claude": "ok", "opencode": ["ok", true, "ok"],
        "agy": ["ok", true, true, true, true], "pi": ["current", true], "mcode": ["ok", true, false, true, true] });
    let other = json!({ "codex": [true, false, "ok"], "claude": "ok", "opencode": ["ok", false, "ok"],
        "agy": ["ok", true, true, false, true], "pi": ["old", true], "mcode": ["ok", true, false, false, true] });

    run_old(f, &command("install")).passed();
    assert_eq!(old_states(), current);
    // The files are those of 1.26.0, and this version finds an older ASB in each app.
    assert_eq!(new_states(), other);
    assert!(starts_bun());
    f.run(&command("install")).passed();
    assert_eq!((new_states(), starts_bun(), f.copies().len()), (current.clone(), false, 1));
    // Back to 1.26.0.
    assert_eq!(old_states(), other);
    run_old(f, &command("install")).passed();
    assert_eq!((old_states(), new_states(), starts_bun()), (current.clone(), other.clone(), true));

    // Each version also removes the files of the other one. All files of the user are as before.
    let rest = |f: &Fixture| without(snapshot(&f.home), &[".local", ".asb-backup"]);
    let mut wanted = without(user_files, &[".local"]);
    f.run(&command("uninstall")).passed();
    // An empty folder stays, as in 1.26.0.
    for folder in [
        ".codex/skills",
        ".claude/skills",
        ".config/opencode/plugins",
        ".config/opencode/skills",
        ".pi/agent/extensions",
    ] {
        wanted.insert(folder.into(), "directory".into());
    }
    assert_eq!(rest(f), wanted);
    f.run(&command("install")).passed();
    run_old(f, &command("uninstall")).passed();
    assert_eq!(rest(f), wanted);
    // 1.26.0 does not know the private copy. The next command of this version for one of these apps takes it away.
    assert_eq!(f.copies().len(), 1);
    f.run(&["uninstall", "--pi"]).passed();
    assert!(f.copies().is_empty());
}
