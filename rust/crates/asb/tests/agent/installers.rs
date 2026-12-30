//! The command lines, the output, and the exit codes of `test/claude-hook.test.mjs`, `test/codex-hook.test.mjs`, `test/agy-hook.test.mjs`, and
//! `test/windows-phone-hooks.test.mjs`. The tests of `asb_core::hook_install` have the files.

use asb_core::hook_install::{MAX_SETTINGS_BYTES, codex};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::symlink;

use asb::agent::hooks::{HookReply, HookSetup, agy_hook_setup, claude_hook, codex_hook};
use asb_core::folder::read_dir_sorted;
use asb_core::hook_install::agy::{agy_hook_entry, agy_title_entry};
use asb_core::hook_install::claude::HOOK_TIMEOUT;
use asb_core::process::{RunOptions, run_command};

use super::*;

const LAUNCHER: &str = "/opt/asb-test/bin/asb";
const WINDOWS_LAUNCHER: &str = r"C:\Users\A B\AppData\Roaming\npm\asb.cmd";
const HOOK_LINE: &str = "agy hook (~/.gemini/config/hooks.json)";
const TITLE_LINE: &str = "agy title (~/.gemini/antigravity-cli/settings.json)";

type Installer = fn(&[String], &HookSetup) -> io::Result<HookReply>;

/// A made-up home folder.
struct Folder {
    temp: tempfile::TempDir,
    env: Env,
}

impl Folder {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = |name: &str| temp.path().join(name).to_str().unwrap().to_owned();
        let home = temp.path().to_str().unwrap().to_owned();
        let env = [
            ("HOME", home),
            ("XDG_CONFIG_HOME", path("config")),
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("ASB_INSTALLED_LAUNCHER", LAUNCHER.to_owned()),
        ];
        let env = env.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
        Self { temp, env }
    }

    fn path(&self, name: &str) -> String {
        self.temp.path().join(name).to_str().unwrap().to_owned()
    }

    fn folder(&self, name: &str) -> String {
        fs::create_dir_all(self.path(name)).unwrap();
        self.path(name)
    }

    /// A profile folder with this file.
    fn profile(&self, name: &str, file: &str, value: &Value) -> String {
        let folder = self.folder(name);
        write_json(format!("{folder}/{file}"), value);
        folder
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    fn value(&self, name: &str) -> Value {
        serde_json::from_str(&self.read(name)).unwrap()
    }

    /// The environment with these changes; an empty value stays in it.
    fn env(&self, change: &[(&str, &str)]) -> Env {
        let mut env = self.env.clone();
        env.extend(change.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
        env
    }

    fn run_in(&self, env: &Env, args: &[&str]) -> Output {
        run(PROGRAM, &[&["agent"], args].concat(), env, self.temp.path(), b"")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.env, args)
    }

    /// Each file with its content, and each folder and link.
    fn tree(&self) -> BTreeMap<String, String> {
        let mut tree = BTreeMap::new();
        let mut folders = vec![self.path("")];
        while let Some(folder) = folders.pop() {
            for name in read_dir_sorted(&folder).unwrap() {
                let path = format!("{}/{name}", folder.trim_end_matches('/'));
                let info = fs::symlink_metadata(&path).unwrap();
                let text = if info.is_file() { fs::read_to_string(&path).unwrap() } else { String::new() };
                if info.is_dir() {
                    folders.push(path.clone());
                }
                tree.insert(path, format!("{:o} {text}", info.permissions().mode()));
            }
        }
        tree
    }
}

/// An installer in this program. The lines have no line break at the end.
fn call(
    install: Installer,
    env: &Env,
    platform: Platform,
    args: &[&str],
    before_rename: &dyn Fn(&Path) -> io::Result<()>,
) -> Output {
    let (stdout, stderr) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let (log, error) = (
        |line: &str| stdout.borrow_mut().push(line.to_owned()),
        |line: &str| stderr.borrow_mut().push(line.to_owned()),
    );
    let setup = HookSetup { platform, log: &log, error: &error, before_rename, ..HookSetup::new(env) };
    let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let code = install(&args, &setup).unwrap().code;
    Output { code, stdout: stdout.take().join("\n"), stderr: stderr.take().join("\n") }
}

/// The hook entry of an app.
fn entry(matcher: &str, command: &str, timeout: u32) -> Value {
    json!({ "matcher": matcher, "hooks": [{ "type": "command", "command": command, "timeout": timeout }] })
}

fn claude_entry(launcher: &str, timeout: u32) -> Value {
    entry("*", &format!("{launcher} agent claude-wait"), timeout)
}

fn requests(entry: &Value) -> Value {
    json!({ "hooks": { "PermissionRequest": [entry] } })
}

/// `test/claude-hook.test.mjs` 176, 189
#[test]
fn claude_invalid_settings_are_refused_and_no_content_reaches_the_output() {
    let home = Folder::new();
    let folder = home.folder("bad");
    let marker = "MADE-UP-SECRET-7f3a";
    let texts = [
        "{bad",
        "[]",
        "null",
        "\"x\"",
        r#"{"hooks":[]}"#,
        r#"{"hooks":{"PermissionRequest":{}}}"#,
        r#"{"hooks":null}"#,
        &format!(r#"{{"env":{{"API_KEY":"{marker}"#),
        &format!(r#"{{"env":{{"API_KEY":"{marker}"}},"hooks":{{"PermissionRequest":"{marker}-broken"}}}}"#),
    ];
    for text in texts {
        fs::write(format!("{folder}/settings.json"), text).unwrap();
        let before = home.tree();
        for (action, code, key) in [("install", 1, "result"), ("remove", 1, "result"), ("status", 0, "state")] {
            let output = home.run(&["claude-hook", action, "--config-dir", &folder]);
            assert_eq!(output, Output::new(code, "Claude ~/bad: invalid settings\n", ""), "{text}");
            let output = home.run(&["claude-hook", action, "--config-dir", &folder, "--json"]);
            let targets = json!({ "targets": [{ "dir": folder, key: "invalid settings" }] });
            assert_eq!(output, Output::new(code, &format!("{targets}\n"), ""), "{text}");
        }
        assert_eq!(home.tree(), before, "{text}");
    }
}

/// `test/claude-hook.test.mjs` 262
#[test]
fn claude_status_reports_each_state_and_json_gives_one_object() {
    let home = Folder::new();
    let other = entry("AskUserQuestion", "/usr/local/bin/notify-question", 30);
    let states = [
        ("p-installed", Some(requests(&claude_entry(LAUNCHER, HOOK_TIMEOUT))), "installed"),
        ("p-none", Some(requests(&other)), "not installed"),
        ("p-missing", None, "not installed"),
        ("p-other", Some(requests(&claude_entry("/old/place/asb", 900))), "other launcher"),
        ("p-timeout", Some(requests(&claude_entry(LAUNCHER, 900))), "other launcher"),
        ("p-invalid", Some(json!([])), "invalid settings"),
    ];
    for (name, settings, _) in &states {
        home.folder(name);
        if let Some(settings) = settings {
            home.profile(name, "settings.json", settings);
        }
    }
    for (name, _, state) in states.iter().chain([&("p-absent", None, "not found")]) {
        let folder = home.path(name);
        let output = home.run(&["claude-hook", "status", "--config-dir", &folder]);
        assert_eq!(output, Output::new(0, &format!("Claude ~/{name}: {state}\n"), ""));
        let output = home.run(&["claude-hook", "status", "--json", "--config-dir", &folder]);
        assert_eq!(output.json(), json!({ "targets": [{ "dir": folder, "state": state }] }));
    }
    let absent = home.path("p-absent");
    assert_eq!(home.run(&["claude-hook", "install", "--config-dir", &absent]).stdout, "Claude ~/p-absent: not found\n");
    assert!(!Path::new(&absent).exists());
}

/// `test/claude-hook.test.mjs` 136
#[test]
fn install_replaces_the_questions_only_entry_in_place_once_and_status_and_remove_know_both_forms() {
    let home = Folder::new();
    let questions = entry("AskUserQuestion", &format!("{LAUNCHER} agent claude-wait"), HOOK_TIMEOUT);
    let ours = claude_entry(LAUNCHER, HOOK_TIMEOUT);
    let theirs = entry("*", "/usr/local/bin/audit-all", 30);
    let list = |entries: &[&Value]| json!({ "model": "made-up", "hooks": { "PermissionRequest": entries } });
    let run = |action: &str, name: &str, state: &str| {
        let output = home.run(&["claude-hook", action, "--config-dir", &home.path(name)]);
        assert_eq!(output, Output::new(0, &format!("Claude ~/{name}: {state}\n"), ""));
    };
    let old = list(&[&questions, &theirs]);
    let folder = home.profile("questions", "settings.json", &old);
    run("status", "questions", "questions only (run asb agent claude-hook install for approvals)");
    let output = home.run(&["claude-hook", "status", "--json", "--config-dir", &folder]);
    let targets = json!({ "targets": [{ "dir": folder, "state": "installed (questions only)" }] });
    assert_eq!(output, Output::new(0, &format!("{targets}\n"), ""));
    run("install", "questions", "installed");
    assert_eq!(home.value("questions/settings.json"), list(&[&ours, &theirs]));
    assert_eq!(home.value("questions/settings.json.asb-backup"), old);
    run("install", "questions", "unchanged");
    run("status", "questions", "installed");
    run("remove", "questions", "removed");
    assert_eq!(home.value("questions/settings.json"), list(&[&theirs]));
    home.profile("old-only", "settings.json", &old);
    home.profile("both", "settings.json", &list(&[&questions, &theirs, &ours]));
    for name in ["old-only", "both"] {
        run("remove", name, "removed");
        assert_eq!(home.value(&format!("{name}/settings.json")), list(&[&theirs]));
    }
    home.profile("both-install", "settings.json", &list(&[&questions, &theirs, &ours]));
    run("status", "both-install", "other launcher");
    run("install", "both-install", "installed");
    assert_eq!(home.value("both-install/settings.json"), list(&[&ours, &theirs]));
}

/// `test/claude-hook.test.mjs` 281, 293; `test/codex-hook.test.mjs` 146
#[test]
fn a_bad_command_line_and_a_missing_launcher_change_nothing() {
    let home = Folder::new();
    let folder = home.profile("profile", "settings.json", &json!({}));
    let before = home.tree();
    for (app, option) in [("claude-hook", "--config-dir"), ("codex-hook", "--codex-home")] {
        let control = format!("{folder}\t");
        let wrong: [&[&str]; 9] = [
            &["install", option, "profile"],
            &["status", option, "./profile"],
            &["install", option, &control],
            &["install", option],
            &["bogus"],
            &["bogus", option, &folder],
            &[],
            &["install", "--json", "--json"],
            &["install", "--other", &folder],
        ];
        for args in wrong {
            let output = home.run(&[&[app], args].concat());
            assert_eq!((output.code, &*output.stdout), (2, ""), "{app} {args:?}");
        }
        for launcher in ["", "relative/asb"] {
            let env = home.env(&[("ASB_INSTALLED_LAUNCHER", launcher)]);
            let text = format!("Run {app} install from the installed asb (ASB_INSTALLED_LAUNCHER is not set).\n");
            assert_eq!(home.run_in(&env, &[app, "install", option, &folder]), Output::new(1, "", &text));
        }
    }
    let absent = home.path("absent");
    let output = home.run(&["codex-hook", "install", "--codex-home", &absent, "--json"]);
    let targets = json!({ "targets": [{ "dir": absent, "result": "not found" }] });
    assert_eq!(output, Output::new(1, &format!("{targets}\n"), "Codex has not run here (no ~/absent).\n"));
    assert_eq!(home.tree(), before);
}

/// `test/claude-hook.test.mjs` 306
#[test]
fn the_claude_targets_are_the_enabled_profiles_of_the_asb_sources() {
    let home = Folder::new();
    for name in ["profile-one", "profile-two", "profile-off", "profile-transcripts", "config/asb"] {
        home.folder(name);
    }
    let second = home.profile("profile-two", "settings.json", &requests(&claude_entry(LAUNCHER, HOOK_TIMEOUT)));
    let source = |id: &str, folder: &str, is_enabled: bool| {
        json!({ "id": id, "provider": "claude-desktop-code", "label": id, "dataDir": home.path(&format!("app-{id}")),
            "projectsDir": home.path(folder), "launcher": "", "enabled": is_enabled })
    };
    let codex = json!({ "id": "codex", "provider": "codex", "label": "Codex", "dataDir": home.path(".codex"), "launcher": "", "enabled": true });
    let sources = [
        codex,
        source("claude-desktop-code", "profile-one/projects", true),
        source("claude-two", "profile-two/projects", true),
        source("claude-off", "profile-off/projects", false),
        source("claude-four", "profile-transcripts/transcripts", true),
    ];
    write_json(home.path("config/asb/sources.json"), &json!({ "version": 1, "sources": sources }));
    let first = home.path("profile-one");
    let states =
        json!({ "targets": [{ "dir": first, "state": "not installed" }, { "dir": second, "state": "installed" }] });
    for env in [home.env.clone(), home.env(&[("CLAUDE_CONFIG_DIR", &home.path("profile-off"))])] {
        assert_eq!(home.run_in(&env, &["claude-hook", "status", "--json"]).json(), states);
    }
    let installed = Output::new(0, "Claude ~/profile-one: installed\nClaude ~/profile-two: unchanged\n", "");
    assert_eq!(home.run(&["claude-hook", "install"]), installed);
    for name in ["profile-off", "profile-transcripts"] {
        assert!(read_dir_sorted(home.path(name)).unwrap().is_empty());
    }
}

/// `test/claude-hook.test.mjs` 417
#[test]
fn a_write_between_the_read_and_the_rename_asks_for_a_new_run() {
    let home = Folder::new();
    for (action, settings) in
        [("install", json!({ "model": "made-up" })), ("remove", requests(&claude_entry(LAUNCHER, HOOK_TIMEOUT)))]
    {
        let folder = home.profile("race", "settings.json", &settings);
        let file = format!("{folder}/settings.json");
        let change = |_: &Path| fs::write(&file, format!("{settings} "));
        let output = call(claude_hook, &home.env, Platform::Linux, &[action, "--config-dir", &folder], &change);
        let stdout = format!("Claude {folder}: settings changed");
        assert_eq!(output, Output::new(1, &stdout, "Settings changed during the install. Run it again."));
        assert_eq!(home.read("race/settings.json"), format!("{settings} "));
        assert_eq!(read_dir_sorted(&folder).unwrap(), ["settings.json"]);
    }
}

/// `test/claude-hook.test.mjs` 431, with the real program as the installed launcher
#[test]
fn the_written_claude_command_runs_the_installed_launcher() {
    let home = Folder::new();
    let folder = home.folder("run");
    let env = home.env(&[("ASB_INSTALLED_LAUNCHER", PROGRAM)]);
    assert_eq!(home.run_in(&env, &["claude-hook", "install", "--config-dir", &folder]).code, 0);
    let command = home.value("run/settings.json")["hooks"]["PermissionRequest"][0]["hooks"][0]["command"].take();
    assert_eq!(command, format!("{PROGRAM} agent claude-wait"));
    let output = run("/bin/sh", &["-c", command.as_str().unwrap()], &env, home.temp.path(), b"not json {");
    assert_eq!(output, Output::new(0, "", ""));
}

/// `test/codex-hook.test.mjs` 43, 100, 128
#[test]
fn codex_status_install_and_remove_on_an_explicit_home() {
    let home = Folder::new();
    let folder = home.folder("codex-one");
    let run = |action: &str| {
        let output = home.run(&["codex-hook", action, "--codex-home", &folder, "--json"]);
        assert_eq!((output.code, &*output.stderr), (0, ""));
        output.json()["targets"][0].take()
    };
    assert_eq!(run("status"), json!({ "dir": folder, "state": "not installed" }));
    assert_eq!(run("install"), json!({ "dir": folder, "result": "installed" }));
    let saved = requests(&entry(".*", &format!("{LAUNCHER} agent codex-wait"), codex::HOOK.timeout));
    assert_eq!(home.read("codex-one/hooks.json"), format!("{}\n", serde_json::to_string_pretty(&saved).unwrap()));
    assert_eq!(run("status"), json!({ "dir": folder, "state": "installed" }));
    assert_eq!(run("remove"), json!({ "dir": folder, "result": "removed" }));
    assert_eq!(run("remove"), json!({ "dir": folder, "result": "not installed" }));
    home.profile(
        "codex-one",
        "hooks.json",
        &requests(&entry(".*", "'/opt/old asb' agent codex-wait", codex::HOOK.timeout)),
    );
    let mut env = home.env.clone();
    env.shift_remove("ASB_INSTALLED_LAUNCHER");
    let any_launcher = home.run_in(&env, &["codex-hook", "status", "--codex-home", &folder]);
    assert_eq!(any_launcher, Output::new(0, "Codex ~/codex-one: installed\n", ""));
    let before = home.tree();
    for suffix in ["'", "\n", "\t", "\u{7f}", "\u{9f}"] {
        let env = home.env(&[("ASB_INSTALLED_LAUNCHER", &format!("/opt/asb & $shell{suffix}"))]);
        let output = home.run_in(&env, &["codex-hook", "install", "--codex-home", &folder]);
        assert_eq!(output.code, 1);
        assert!(output.stderr.contains("a quote or a control character"), "{output:?}");
    }
    assert_eq!(home.tree(), before);
}

#[test]
fn mcode_status_install_and_remove_of_a_given_file_and_bad_command_lines_change_nothing() {
    let home = Folder::new();
    let file = home.profile("mcode", "hooks.json", &json!({ "other": 1, "hooks": {} }));
    let file = format!("{file}/hooks.json");
    let run = |action: &str| {
        let output = home.run(&["mcode-hook", action, "--file", &file, "--json"]);
        assert_eq!((output.code, &*output.stderr), (0, ""), "{action}");
        output.json()
    };
    assert_eq!(run("status"), json!({ "file": file, "state": "not installed" }));
    assert_eq!(run("install"), json!({ "file": file, "result": "installed" }));
    let saved = home.value("mcode/hooks.json");
    assert_eq!((&saved["enabled"], &saved["other"]), (&json!(true), &json!(1)));
    assert!(saved["hooks"].to_string().contains(&format!("'{LAUNCHER}' agent mcode-hook")), "{saved}");
    assert_eq!(run("status"), json!({ "file": file, "state": "installed" }));
    let before = home.tree();
    for (args, code, stderr) in [
        (&["mcode-hook", "install", "--file", "hooks.json"][..], 2, "Usage: asb agent mcode-hook"),
        (&["mcode-hook", "install", "--data-dir", "data"], 2, "Usage: asb agent mcode-hook"),
        (&["mcode-hook", "install", "--other", "/x"], 2, "Usage: asb agent mcode-hook"),
    ] {
        let output = home.run(args);
        assert_eq!((output.code, output.stderr.contains(stderr)), (code, true), "{args:?} {output:?}");
    }
    for (launcher, text) in [("", "from the installed asb"), ("/opt/asb'\n", "cannot run the mcode hook")] {
        let env = home.env(&[("ASB_INSTALLED_LAUNCHER", launcher)]);
        let output = home.run_in(&env, &["mcode-hook", "install", "--file", &file]);
        assert_eq!((output.code, output.stderr.contains(text)), (1, true), "{launcher:?} {output:?}");
    }
    assert_eq!(home.tree(), before);
    assert_eq!(run("remove"), json!({ "file": file, "result": "removed" }));
    assert_eq!(run("status"), json!({ "file": file, "state": "not installed" }));
}

/// `test/asb-phone-api.test.mjs` 92: the command. `part_wiring/engine.rs` has the engine with the same sources.
#[test]
fn the_codex_targets_are_the_enabled_homes_of_the_asb_sources() {
    let home = Folder::new();
    let folder = |name: &str| home.folder(name);
    let source = |id: &str, provider: &str, is_enabled: bool| json!({ "id": id, "label": id, "launcher": "", "provider": provider, "dataDir": folder(id), "enabled": is_enabled });
    let sources = [
        source("codex", "codex", true),
        source("codex-two", "codex", true),
        source("codex-off", "codex", false),
        source("claude-desktop-code", "claude-desktop-code", true),
    ];
    let hooks = requests(&entry(".*", &format!("{LAUNCHER} agent codex-wait"), codex::HOOK.timeout));
    home.profile("codex", "hooks.json", &hooks);
    home.profile("config/asb", "sources.json", &json!({ "version": 1, "sources": sources }));
    let targets = json!({ "targets": [{ "dir": home.path("codex"), "state": "installed" }, { "dir": home.path("codex-two"), "state": "not installed" }] });
    assert_eq!(home.run(&["codex-hook", "status", "--json"]), Output::new(0, &format!("{targets}\n"), ""));
}

fn agy(home: &Folder, args: &[&str]) -> Output {
    home.run(&[&["agy-hook"], args].concat())
}

/// The output of `agy-hook` for both files.
fn both(hook: &str, title: &str) -> String {
    format!("{HOOK_LINE}: {hook}\n{TITLE_LINE}: {title}\n")
}

/// `test/agy-hook.test.mjs` 158, 168
#[test]
fn agy_install_needs_its_folder_and_reports_each_step() {
    let home = Folder::new();
    let refused = Output::new(1, "", "agy has not run for this user (no ~/.gemini).\n");
    assert_eq!(agy(&home, &["install"]), refused);
    for action in ["status", "remove"] {
        assert_eq!(agy(&home, &[action]), Output::new(0, &both("not installed", "not installed"), ""));
    }
    assert!(home.tree().is_empty());
    home.folder(".gemini");
    assert_eq!(agy(&home, &["install"]), Output::new(0, &both("installed", "no agy"), ""));
    let entry = json!({ "asb": agy_hook_entry(LAUNCHER, Platform::Linux).to_value() });
    let saved = format!("{}\n", serde_json::to_string_pretty(&entry).unwrap());
    assert_eq!(home.read(".gemini/config/hooks.json"), saved);
    let before = home.tree();
    let (file, title) = (home.path(".gemini/config/hooks.json"), home.path(".gemini/antigravity-cli/settings.json"));
    let targets = json!({ "targets": [{ "file": file, "result": "unchanged", "kind": "hooks" }, { "file": title, "result": "no agy", "kind": "title" }] });
    assert_eq!(agy(&home, &["install", "--json"]), Output::new(0, &format!("{targets}\n"), ""));
    assert_eq!(home.tree(), before);
    assert_eq!(agy(&home, &["remove"]), Output::new(0, &both("removed", "not installed"), ""));
    assert_eq!(home.value(".gemini/config/hooks.json"), json!({}));
}

/// The library takes `~/.gemini` away directly before the first new folder, which is after the check.
#[cfg(target_env = "gnu")]
#[test]
fn agy_install_makes_no_folder_when_the_one_of_agy_goes_away_after_the_check() {
    let home = Folder::new();
    home.folder(".gemini");
    let [source, library] = ["away.c", "away.so"].map(|name| home.path(name));
    let code = "#include <fcntl.h>\n#include <stdio.h>\n#include <sys/stat.h>\nint mkdir(const char *path, mode_t mode) {\n\
        static int is_away = 0;\n if (!is_away) is_away = rename(\".gemini\", \"moved\") == 0;\n return mkdirat(AT_FDCWD, path, mode); }\n";
    fs::write(&source, code).unwrap();
    run_command("cc", &["-shared", "-fPIC", "-o", &library, &source], &RunOptions::default()).unwrap();
    let output = home.run_in(&home.env(&[("LD_PRELOAD", &library)]), &["agy-hook", "install"]);
    assert_eq!(output, Output::new(1, &both("cannot write", "no agy"), ""));
    assert_eq!(read_dir_sorted(home.path("")).unwrap(), ["away.c", "away.so", "moved"]);
    assert!(read_dir_sorted(home.path("moved")).unwrap().is_empty());
}

/// `test/agy-hook.test.mjs` 185
#[test]
fn agy_install_and_remove_of_a_given_file_keep_the_other_keys_and_the_first_backup() {
    let home = Folder::new();
    let value = json!({ "theirs": { "Stop": [{ "type": "command", "command": "/usr/local/bin/made-up" }] }, "asb": { "Stop": [] }, "last": { "made": "up" } });
    let file = format!("{}/hooks.json", home.profile("ws/.agents", "hooks.json", &value));
    chmod(&file, 0o640);
    let run = |action: &str, state: &str, title: &str| {
        let shown = format!("agy hook (~/ws/.agents/hooks.json): {state}\n{TITLE_LINE}: {title}\n");
        assert_eq!(agy(&home, &[action, "--file", &file]), Output::new(0, &shown, ""));
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
        // As text, because the order of the keys counts.
        home.value("ws/.agents/hooks.json").to_string()
    };
    let ours = agy_hook_entry(LAUNCHER, Platform::Linux).to_value();
    let (theirs, last) = (&value["theirs"], &value["last"]);
    assert_eq!(run("status", "changed", "not installed"), value.to_string());
    let installed = json!({ "theirs": theirs, "asb": ours, "last": last });
    assert_eq!(run("install", "installed", "no agy"), installed.to_string());
    assert_eq!(home.read("ws/.agents/hooks.json.asb-backup"), value.to_string());
    let removed = json!({ "theirs": theirs, "last": last });
    assert_eq!(run("remove", "removed", "not installed"), removed.to_string());
    let again = json!({ "theirs": theirs, "last": last, "asb": ours });
    assert_eq!(run("install", "installed", "no agy"), again.to_string());
    assert_eq!(home.read("ws/.agents/hooks.json.asb-backup"), value.to_string());
    assert_eq!(read_dir_sorted(home.path("ws/.agents")).unwrap(), ["hooks.json", "hooks.json.asb-backup"]);
}

/// `test/agy-hook.test.mjs` 208
#[test]
fn agy_status_reports_each_state_of_a_given_file() {
    let home = Folder::new();
    let file = home.path("ws/hooks.json");
    let state = |value: Option<Value>| {
        if let Some(value) = value {
            home.profile("ws", "hooks.json", &value);
        }
        agy(&home, &["status", "--json", "--file", &file]).json()["targets"][0].take()
    };
    let expected = |state: &str| json!({ "file": file, "state": state, "kind": "hooks" });
    let entry = |launcher: &str| agy_hook_entry(launcher, Platform::Linux).to_value();
    let mut edited = entry(LAUNCHER);
    edited["Stop"][0]["timeout"] = 30.into();
    assert_eq!(state(None), expected("not installed"));
    assert_eq!(state(Some(json!({ "made": "up" }))), expected("not installed"));
    assert_eq!(state(Some(json!({ "asb": entry(LAUNCHER) }))), expected("installed"));
    assert_eq!(state(Some(json!({ "asb": entry("/other/asb") }))), expected("changed"));
    assert_eq!(state(Some(json!({ "asb": edited }))), expected("changed"));
    assert_eq!(state(Some(json!([]))), expected("invalid settings"));
    home.profile("ws", "hooks.json", &json!({ "asb": { "Stop": [] } }));
    let shown = format!("agy hook (~/ws/hooks.json): changed\n{TITLE_LINE}: not installed\n");
    assert_eq!(agy(&home, &["status", "--file", &file]), Output::new(0, &shown, ""));
}

/// `test/agy-hook.test.mjs` 229, 242, 254
#[test]
fn agy_refuses_unsafe_launchers_invalid_files_and_bad_command_lines() {
    let home = Folder::new();
    let launcher = home.path("real-asb");
    home.folder(".gemini");
    let file = format!("{}/hooks.json", home.folder("bad"));
    let run = |launcher: &str, action: &str| {
        home.run_in(&home.env(&[("ASB_INSTALLED_LAUNCHER", launcher)]), &["agy-hook", action])
    };
    let install = |launcher: &str| run(launcher, "install");
    let before = home.tree();
    let unsafe_path = "The installed launcher path has a quote or a control character. The agy hook cannot use it.\n";
    let no_launcher = "Run agy-hook install from the installed asb (ASB_INSTALLED_LAUNCHER is not set).\n";
    for (launcher, text) in [
        ("/opt/it's/asb", unsafe_path),
        ("/opt/a\nb/asb", unsafe_path),
        ("relative/asb", no_launcher),
        ("", no_launcher),
    ] {
        assert_eq!(install(launcher), Output::new(1, "", text));
    }
    let mut env = home.env.clone();
    env.shift_remove("ASB_INSTALLED_LAUNCHER").unwrap();
    assert_eq!(home.run_in(&env, &["agy-hook", "install"]), Output::new(1, "", no_launcher));
    assert_eq!(home.tree(), before);
    let shown = |title: &str| format!("agy hook (~/bad/hooks.json): invalid settings\n{TITLE_LINE}: {title}\n");
    for text in [
        "[]",
        "\"text\"",
        "null",
        "not json {",
        &format!(r#"{{"made":"{}"}}"#, "x".repeat(MAX_SETTINGS_BYTES as usize)),
    ] {
        fs::write(&file, text).unwrap();
        for (action, title) in [("install", "no agy"), ("remove", "not installed")] {
            assert_eq!(agy(&home, &[action, "--file", &file]), Output::new(1, &shown(title), ""));
        }
        assert!(home.read("bad/hooks.json") == text);
    }
    fs::remove_file(&file).unwrap();
    symlink(home.path("missing.json"), &file).unwrap();
    assert_eq!(agy(&home, &["install", "--file", &file]), Output::new(1, &shown("no agy"), ""));
    let wrong: [&[&str]; 4] = [
        &["install", "--file"],
        &["install", "--file", "relative.json"],
        &["status", "--json", "--json"],
        &["install", "--dir", &file],
    ];
    for args in wrong {
        assert_eq!(agy(&home, args).code, 2, "{args:?}");
    }
    // The other words are for the hook client of agy, but not for `asb features`.
    for args in [[].as_slice(), &["wipe"]] {
        assert_eq!(call(agy_hook_setup, &home.env, Platform::Linux, args, &|_| Ok(())).code, 2, "{args:?}");
    }
    fs::write(&launcher, "").unwrap();
    symlink(&launcher, home.path("link-asb")).unwrap();
    assert_eq!(install(&home.path("link-asb")).code, 0);
    let entry = agy_hook_entry(&launcher, Platform::Linux).to_value();
    assert_eq!(home.value(".gemini/config/hooks.json"), json!({ "asb": entry }));
    assert_eq!(run(&home.path("link-asb"), "status"), Output::new(0, &both("installed", "not installed"), ""));
}

/// `test/agy-hook.test.mjs` 302
#[test]
fn agy_reports_both_targets_in_text_and_json_and_ends_with_1_on_a_refused_title_write() {
    let home = Folder::new();
    home.folder(".gemini/antigravity-cli");
    let title = home.path(".gemini/antigravity-cli/settings.json");
    assert_eq!(agy(&home, &["install"]), Output::new(0, &both("installed", "installed"), ""));
    let targets = |key: &str, value: &str| {
        let file = home.path(".gemini/config/hooks.json");
        json!({ "targets": [{ "file": file, key: value, "kind": "hooks" }, { "file": title, key: value, "kind": "title" }] })
    };
    assert_eq!(agy(&home, &["install", "--json"]).json(), targets("result", "unchanged"));
    assert_eq!(agy(&home, &["status", "--json"]).json(), targets("state", "installed"));
    assert_eq!(agy(&home, &["remove"]), Output::new(0, &both("removed", "removed"), ""));
    write_json(&title, &json!({ "title": { "type": "command", "command": "custom", "enabled": true } }));
    assert_eq!(agy(&home, &["install"]), Output::new(0, &both("installed", "other"), ""));
    fs::write(&title, "not json").unwrap();
    assert_eq!(agy(&home, &["install"]), Output::new(1, &both("unchanged", "invalid settings"), ""));
}

fn windows(install: Installer, env: &Env, args: &[&str]) -> Output {
    call(install, env, Platform::Windows, &[args, &["--json"]].concat(), &|_| Ok(()))
}

/// `test/agy-hook.test.mjs` 366
#[test]
fn windows_agy_install_status_and_remove_use_the_cmd_entries_under_userprofile() {
    let home = Folder::new();
    home.folder(".gemini/antigravity-cli");
    let env = |launcher: &str| {
        let env = [
            ("USERPROFILE", home.path("")),
            ("APPDATA", home.path("roaming")),
            ("ASB_INSTALLED_LAUNCHER", launcher.to_owned()),
        ];
        env.into_iter().map(|(name, value)| (name.to_owned(), value.trim_end_matches('/').to_owned())).collect()
    };
    let before = home.tree();
    let refusals = [
        ("", "Run agy-hook install from the installed asb (no asb.cmd found)."),
        (
            r"C:\a%b\asb.cmd",
            "The installed launcher path has a quote, a percent sign, or a control character. The agy hook cannot use it.",
        ),
    ];
    for (launcher, text) in refusals {
        assert_eq!(windows(agy_hook_setup, &env(launcher), &["install"]), Output::new(1, "", text));
    }
    assert_eq!(home.tree(), before);
    let env = env(WINDOWS_LAUNCHER);
    let run = |action: &str| {
        let output = windows(agy_hook_setup, &env, &[action]);
        assert_eq!(output.code, 0, "{output:?}");
        output.json()
    };
    run("install");
    let saved = home.value(".gemini/config/hooks.json");
    let command = format!(r#""{WINDOWS_LAUNCHER}" agent agy-hook PreToolUse 2>nul || echo {{"decision":"ask"}}"#);
    assert_eq!(saved["asb"]["PreToolUse"][0]["hooks"][0]["command"], command);
    let title = json!({ "title": agy_title_entry(WINDOWS_LAUNCHER, Platform::Windows).to_value() });
    assert_eq!(home.value(".gemini/antigravity-cli/settings.json"), title);
    let status = run("status");
    assert_eq!([&status["targets"][0]["state"], &status["targets"][1]["state"]], ["installed", "installed"]);
    run("remove");
    for file in [".gemini/config/hooks.json", ".gemini/antigravity-cli/settings.json"] {
        assert_eq!(home.value(file), json!({}));
    }
}

/// `test/windows-phone-hooks.test.mjs` 36, 72
#[test]
fn windows_hook_installs_find_the_npm_launcher_and_refuse_unsafe_or_missing_ones() {
    let home = Folder::new();
    let npm = home.folder("Sam's roaming/npm");
    let launcher = home.path("Sam's roaming/npm/asb.cmd");
    fs::write(&launcher, "").unwrap();
    let env = |change: &[(&str, &str)]| -> Env {
        let (user, roaming, ignored) =
            (home.temp.path().to_str().unwrap(), home.path("Sam's roaming"), home.path("ignored"));
        let env = [("USERPROFILE", user), ("HOME", &ignored), ("APPDATA", &roaming), ("PATH", "")];
        env.iter().chain(change).map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
    };
    let targets = |folder: &str, key: &str, value: &str| {
        Output::new(0, &json!({ "targets": [{ "dir": folder, key: value }] }).to_string(), "")
    };
    let missing = home.path("missing");
    let apps: [(Installer, &str, &str, &str); 2] = [
        (claude_hook, ".claude", "--config-dir", "settings.json"),
        (codex_hook, ".codex", "--codex-home", "hooks.json"),
    ];
    for (install, name, option, file) in apps {
        let own = json!({ "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "echo own hook" }] }] } });
        let folder = home.profile(name, file, &own);
        let run = |action: &str, change: &[(&str, &str)]| windows(install, &env(change), &[action, option, &folder]);
        // The default targets are below USERPROFILE, not HOME.
        assert_eq!(windows(install, &env(&[]), &["status"]), targets(&folder, "state", "not installed"));
        assert_eq!(run("install", &[]), targets(&folder, "result", "installed"));
        assert_eq!(run("status", &[]), targets(&folder, "state", "installed"));
        let other = [("ASB_INSTALLED_LAUNCHER", r"D:\Other\asb.cmd")];
        assert_eq!(run("status", &other), targets(&folder, "state", "other launcher"));
        assert_eq!(run("install", &[]), targets(&folder, "result", "unchanged"));
        assert_eq!(run("remove", &[("APPDATA", &missing)]), targets(&folder, "result", "removed"));
        assert_eq!(home.value(&format!("{name}/{file}")), own);
        assert_eq!(home.read(&format!("{name}/{file}.asb-backup")), own.to_string());
    }
    let folder = home.folder("explicit");
    let install = |change: &[(&str, &str)]| windows(codex_hook, &env(change), &["install", "--codex-home", &folder]);
    let no_launcher = "ASB cannot find asb.cmd. Install ASB with npm and put its launcher on PATH.";
    assert_eq!(install(&[("APPDATA", &missing)]), Output::new(1, "", no_launcher));
    let unsafe_path = "The installed launcher path has a shell or control character. The hook cannot use it.";
    let unsafe_launcher = [("ASB_INSTALLED_LAUNCHER", r"D:\%variable%\asb.cmd")];
    assert_eq!(install(&unsafe_launcher), Output::new(1, "", unsafe_path));
    assert_eq!(install(&[("APPDATA", &missing), ("PATH", &npm)]), targets(&folder, "result", "installed"));
    let command = home.value("explicit/hooks.json")["hooks"]["PermissionRequest"][0]["hooks"][0]["command"].take();
    assert_eq!(command, format!("\"{launcher}\" agent codex-wait"));
}
