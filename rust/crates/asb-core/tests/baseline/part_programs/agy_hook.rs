//! `test/agy-hook.test.mjs` at the functions of the installer. The lines, the exit codes, and the refusals of `asb agent agy-hook` go with part 3B2.

use asb_core::hook_install::MAX_SETTINGS_BYTES;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use asb_core::hook_install::HookAction::{self, Install, Remove};
use asb_core::hook_install::agy::{
    agy_home, agy_hook_entry, agy_hook_line, agy_hook_state, agy_hook_status, agy_hooks_file, agy_launcher,
    agy_settings_file, agy_title_entry, agy_title_state, change_agy_hook, change_agy_title, usable_launcher,
};
use asb_core::js::Lossless;
use asb_core::platform::Platform::{self, Linux, Windows};
use asb_core::safe_file::set_mode;
use serde_json::{Value, json};

use super::{file_mode, read_json, tree};
use crate::support::{at, env, names};

const LAUNCHER: &str = "/opt/asb-test/bin/asb";
const WINDOWS_LAUNCHER: &str = r"C:\Users\A B\AppData\Roaming\npm\asb.cmd";
const SHELLS: [&str; 2] = ["/bin/sh", "/bin/bash"];
const EVENTS: [(&str, &str); 2] = [("PreToolUse", r#"{"decision":"ask"}"#), ("Stop", "{}")];

struct Home {
    dir: tempfile::TempDir,
    hooks: String,
    title: String,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        let (hooks, title) = (agy_hooks_file(home), agy_settings_file(home));
        Self { dir, hooks, title }
    }

    /// Makes the folder of agy with this file.
    fn with_hooks(text: &str) -> Self {
        let home = Self::new();
        fs::create_dir_all(Path::new(&home.hooks).parent().unwrap()).unwrap();
        fs::write(&home.hooks, text).unwrap();
        home
    }

    fn hook(&self, action: HookAction) -> &'static str {
        change_agy_hook(action, &self.hooks, LAUNCHER, Linux, &|_| Ok(()))
    }

    fn title(&self, action: HookAction) -> &'static str {
        change_agy_title(action, &self.title, LAUNCHER, Linux, &|_| Ok(()))
    }

    /// A program of this text.
    fn stub(&self, name: &str, text: &str) -> String {
        let file = at(&self.dir, name);
        fs::write(&file, format!("#!/bin/sh\n{text}\n")).unwrap();
        set_mode(&file, 0o755).unwrap();
        file
    }
}

fn entry(launcher: &str) -> Value {
    agy_hook_entry(launcher, Linux).to_value()
}

fn state(value: Value, launcher: &str, platform: Platform) -> &'static str {
    agy_hook_state(Some(&Lossless::from(value)), launcher, platform)
}

fn title_state(entry: Lossless, launcher: &str, platform: Platform) -> &'static str {
    agy_title_state(Some(&json!({ "title": entry.to_value() }).into()), launcher, platform)
}

/// Runs the installed line of an event with this input: the exit code and the output.
fn run_line(shell: &str, launcher: &str, event: &str, path: &str, input: &str) -> (Option<i32>, String) {
    use std::io::Write as _;
    let mut command = Command::new(shell);
    command.args(["-c", &agy_hook_line(launcher, event, Linux)]).env_clear().env("PATH", path);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    // The program can end before it reads its input.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = child.wait_with_output().unwrap();
    (output.status.code(), String::from_utf8(output.stdout).unwrap())
}

const PATH: &str = "/usr/bin:/bin";

#[test]
fn agy_the_installed_line_is_the_exact_rule_text_for_each_event() {
    let line = |event: &str, neutral: &str| {
        format!(
            "out=$(timeout 5 '{LAUNCHER}' agent agy-hook {event} 2>/dev/null); if [ -n \"$out\" ]; then printf '%s' \"$out\"; else printf '%s' '{neutral}'; fi"
        )
    };
    for (event, neutral) in EVENTS {
        assert_eq!(agy_hook_line(LAUNCHER, event, Linux), line(event, neutral));
    }
    let hooks =
        |event: &str, neutral: &str| json!([{ "type": "command", "command": line(event, neutral), "timeout": 10 }]);
    let tool = |event: &str, neutral: &str| json!([{ "matcher": "^(ask_question|run_command|edit_file|write_file)$", "hooks": hooks(event, neutral) }]);
    let expected = json!({ "SessionStart": hooks("SessionStart", "{}"), "PreInvocation": hooks("PreInvocation", "{}"), "Stop": hooks("Stop", "{}"),
        "PreToolUse": tool("PreToolUse", EVENTS[0].1), "PostToolUse": tool("PostToolUse", "{}") });
    // As text, because the order of the keys counts.
    assert_eq!(entry(LAUNCHER).to_string(), expected.to_string());
    // An entry with the old `^ask_question$` matcher reads as changed.
    let mut old = expected;
    for event in ["PreToolUse", "PostToolUse"] {
        old[event][0]["matcher"] = json!("^ask_question$");
    }
    assert_eq!(state(json!({ "asb": old }), LAUNCHER, Linux), "changed");
}

#[cfg(target_os = "linux")]
#[test]
fn agy_a_missing_launcher_a_kill_after_the_reply_exit_1_a_reply_and_stdin_each_give_one_reply_and_code_0() {
    let home = Home::new();
    let killed = home.stub("killed", "printf '%s' '{\"made\":\"up\"}'\nkill -9 $$");
    let failed = home.stub("failed", "exit 1");
    let replies = home.stub("replies", "printf '%s\\n' '{\"made\":\"reply\"}'");
    let taken = at(&home.dir, "taken");
    let reads = home.stub("reads", &format!("cat > '{taken}'"));
    for shell in SHELLS {
        for (event, neutral) in EVENTS {
            let launchers = [
                (at(&home.dir, "missing"), neutral),
                (killed.clone(), "{\"made\":\"up\"}"),
                (failed.clone(), neutral),
                (replies.clone(), "{\"made\":\"reply\"}"),
            ];
            for (launcher, output) in launchers {
                assert_eq!(
                    run_line(shell, &launcher, event, PATH, ""),
                    (Some(0), output.to_owned()),
                    "{shell} {launcher}"
                );
            }
            let input = format!("{{\"made-up\":\"{shell} {event}\"}}");
            assert_eq!(run_line(shell, &reads, event, PATH, &input), (Some(0), neutral.to_owned()));
            assert_eq!(fs::read_to_string(&taken).unwrap(), input);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn agy_a_launcher_whose_child_sleeps_gives_the_neutral_reply_in_under_6_s_and_leaves_no_process() {
    let home = Home::new();
    std::thread::scope(|scope| {
        for (index, shell) in SHELLS.into_iter().enumerate() {
            let home = &home;
            scope.spawn(move || {
                // The shape of a launcher script with a child. The odd number makes the sleep findable.
                let seconds = format!("30.{}{index}", std::process::id());
                let sleeper = home.stub(&format!("sleeper-{index}"), &format!("sleep {seconds}\nprintf x"));
                let started = Instant::now();
                let result = run_line(shell, &sleeper, "PreToolUse", PATH, "");
                assert_eq!(result, (Some(0), EVENTS[0].1.to_owned()));
                assert!(started.elapsed() < Duration::from_secs(6), "{:?}", started.elapsed());
                let lines = asb_core::folder::read_dir_sorted("/proc").unwrap();
                let lines = lines.iter().filter_map(|pid| fs::read_to_string(format!("/proc/{pid}/cmdline")).ok());
                assert_eq!(lines.filter(|line| line.contains(&seconds) || line.contains(&sleeper)).count(), 0);
            });
        }
    });
}

#[test]
fn agy_without_timeout_on_path_the_line_gives_the_neutral_reply_and_code_0() {
    let home = Home::new();
    let replies = home.stub("replies", "printf '%s' '{\"made\":\"reply\"}'");
    let empty = at(&home.dir, "empty-path");
    fs::create_dir(&empty).unwrap();
    for shell in SHELLS {
        for (event, neutral) in EVENTS {
            assert_eq!(run_line(shell, &replies, event, &empty, ""), (Some(0), neutral.to_owned()), "{shell} {event}");
        }
    }
}

#[test]
fn agy_install_refuses_without_its_folder_and_makes_nothing() {
    let home = Home::new();
    assert_eq!((home.hook(Install), home.title(Install)), ("no agy", "no agy"));
    assert_eq!((home.hook(Remove), home.title(Remove)), ("not installed", "not installed"));
    assert_eq!(agy_hook_status(&home.hooks, LAUNCHER, Linux), "not installed");
    assert_eq!(tree(&home.dir), []);
}

#[test]
fn agy_install_makes_a_private_folder_and_file_a_second_one_changes_nothing_and_a_removal_leaves_an_empty_object() {
    let home = Home::new();
    let gemini = at(&home.dir, ".gemini");
    fs::create_dir(&gemini).unwrap();
    set_mode(&gemini, 0o755).unwrap();
    assert_eq!((home.hook(Install), home.title(Install)), ("installed", "no agy"));
    let expected = json!({ "asb": entry(LAUNCHER) });
    assert_eq!(fs::read_to_string(&home.hooks).unwrap(), format!("{}\n", asb_core::js::stringify_pretty(&expected)));
    let config = Path::new(&home.hooks).parent().unwrap();
    assert_eq!((file_mode(config), file_mode(&home.hooks), file_mode(&gemini)), (0o700, 0o600, 0o755));
    assert_eq!(names(config), ["hooks.json"]);
    let before = (tree(&gemini), tree(config));
    assert_eq!(home.hook(Install), "unchanged");
    assert_eq!((tree(&gemini), tree(config)), before);
    assert_eq!(home.hook(Remove), "removed");
    assert_eq!(read_json(&home.hooks), json!({}));
}

#[test]
fn agy_install_keeps_the_other_keys_in_order_the_mode_and_a_backup_made_once() {
    let theirs = json!({ "Stop": [{ "type": "command", "command": "/usr/local/bin/made-up" }] });
    let value = json!({ "theirs": theirs, "asb": { "Stop": [] }, "last": { "made": "up" } });
    let home = Home::with_hooks(&value.to_string());
    set_mode(&home.hooks, 0o640).unwrap();
    assert_eq!(agy_hook_status(&home.hooks, LAUNCHER, Linux), "changed");
    assert_eq!(home.hook(Install), "installed");
    let mut installed = value.clone();
    installed["asb"] = entry(LAUNCHER);
    let text = || read_json(&home.hooks).to_string();
    assert_eq!(text(), installed.to_string());
    assert_eq!(file_mode(&home.hooks), 0o640);
    let backup = format!("{}.asb-backup", home.hooks);
    assert_eq!(fs::read_to_string(&backup).unwrap(), value.to_string());
    assert_eq!(home.hook(Remove), "removed");
    assert_eq!(text(), json!({ "theirs": theirs, "last": { "made": "up" } }).to_string());
    assert_eq!(home.hook(Install), "installed");
    assert_eq!(fs::read_to_string(&backup).unwrap(), value.to_string());
    assert_eq!(names(Path::new(&home.hooks).parent().unwrap()), ["hooks.json", "hooks.json.asb-backup"]);
    let again = json!({ "theirs": theirs, "last": { "made": "up" }, "asb": entry(LAUNCHER) });
    assert_eq!(text(), again.to_string());
}

#[test]
fn agy_the_state_without_a_launcher_takes_the_launcher_of_the_entry() {
    let other = || entry("/other/asb");
    assert_eq!(state(json!({ "asb": entry(LAUNCHER) }), LAUNCHER, Linux), "installed");
    assert_eq!(state(json!({ "asb": other() }), LAUNCHER, Linux), "changed");
    let mut edited = entry(LAUNCHER);
    edited["Stop"][0]["timeout"] = json!(30);
    assert_eq!(state(json!({ "asb": edited }), LAUNCHER, Linux), "changed");
    assert_eq!(state(json!({ "asb": other() }), "", Linux), "installed");
    let mut more = other();
    more["Extra"] = json!([]);
    assert_eq!(state(json!({ "asb": more }), "", Linux), "changed");
    assert_eq!(state(json!({ "asb": null }), "", Linux), "changed");
    assert_eq!(state(json!({ "made": "up" }), "", Linux), "not installed");
    let title = || agy_title_entry("/other/asb", Linux);
    assert_eq!((title_state(title(), "", Linux), title_state(title(), LAUNCHER, Linux)), ("installed", "other"));
    assert_eq!(agy_title_state(Some(&json!({}).into()), LAUNCHER, Linux), "not installed");
}

#[test]
fn agy_the_lines_can_use_only_a_launcher_path_that_they_can_quote() {
    assert!(usable_launcher(LAUNCHER, Linux));
    for launcher in ["/opt/it's/asb", "/opt/a\nb/asb", "relative/asb", ""] {
        assert!(!usable_launcher(launcher, Linux), "{launcher}");
    }
    for launcher in [WINDOWS_LAUNCHER, r"C:\other\asb.BAT", r"C:\other\asb.EXE"] {
        assert!(usable_launcher(launcher, Windows), "{launcher}");
    }
    let bad = [r"C:\a%b\asb.cmd", "C:\\a\"b\\asb.cmd", "C:\\a\nb\\asb.cmd", r"relative\asb.cmd", r"C:\other\asb.ps1"];
    for launcher in bad {
        assert!(!usable_launcher(launcher, Windows), "{launcher}");
    }
}

#[test]
fn agy_the_launcher_is_the_real_path_of_the_installed_one() {
    let home = Home::new();
    let link = at(&home.dir, "link-asb");
    let launcher = |file: &str| agy_launcher(&env(&[("ASB_INSTALLED_LAUNCHER", file)]), Linux).unwrap();
    symlink(home.stub("real-asb", "exit 0"), &link).unwrap();
    let real = fs::canonicalize(&link).unwrap();
    assert_eq!(launcher(&link), real.to_str().unwrap());
    assert_eq!(launcher(LAUNCHER), LAUNCHER);
    assert_eq!((launcher("relative/asb"), launcher("")), (String::new(), String::new()));
}

#[test]
fn agy_a_file_that_is_too_big_no_object_no_json_or_a_dangling_link_is_refused_with_no_write() {
    let big = format!("{{\"made\":\"{}\"}}", "x".repeat(MAX_SETTINGS_BYTES as usize));
    for text in [&*big, "[]", "\"text\"", "null", "not json {"] {
        let home = Home::with_hooks(text);
        let folder = Path::new(&home.hooks).parent().unwrap();
        let before = tree(folder);
        assert_eq!((home.hook(Install), home.hook(Remove)), ("invalid settings", "invalid settings"), "{text:.20}");
        assert_eq!(tree(folder), before);
    }
    let home = Home::with_hooks("{}");
    fs::remove_file(&home.hooks).unwrap();
    symlink(at(&home.dir, "missing.json"), &home.hooks).unwrap();
    assert_eq!(home.hook(Install), "invalid settings");
    assert!(!fs::exists(at(&home.dir, "missing.json")).unwrap());
}

#[test]
fn agy_the_title_is_installed_kept_and_removed_and_a_title_of_the_owner_stays() {
    let home = Home::new();
    fs::create_dir_all(Path::new(&home.title).parent().unwrap()).unwrap();
    let ours = agy_title_entry(LAUNCHER, Linux).to_value();
    assert_eq!(home.title(Install), "installed");
    assert_eq!(read_json(&home.title), json!({ "title": ours }));
    assert_eq!(home.title(Install), "unchanged");
    fs::write(&home.title, json!({ "theme": "dark", "title": ours, "extra": 1 }).to_string()).unwrap();
    assert_eq!(home.title(Remove), "removed");
    assert_eq!(read_json(&home.title), json!({ "theme": "dark", "extra": 1 }));
    let owner = "{\"theme\":\"dark\",\"title\":{\"type\":\"command\",\"command\":\"echo hi\",\"enabled\":true}}\n";
    fs::write(&home.title, owner).unwrap();
    for action in [Install, Remove] {
        assert_eq!(home.title(action), "other");
        assert_eq!(fs::read_to_string(&home.title).unwrap(), owner);
    }
}

#[test]
fn agy_the_windows_lines_entries_and_states_have_the_exact_cmd_forms() {
    let line =
        |event: &str, neutral: &str| format!("\"{WINDOWS_LAUNCHER}\" agent agy-hook {event} 2>nul || echo {neutral}");
    for (event, neutral) in EVENTS {
        assert_eq!(agy_hook_line(WINDOWS_LAUNCHER, event, Windows), line(event, neutral));
    }
    let asb = agy_hook_entry(WINDOWS_LAUNCHER, Windows).to_value();
    let plain = |event: &str| json!([{ "type": "command", "command": line(event, "{}"), "timeout": 10 }]);
    for event in ["SessionStart", "PreInvocation", "Stop"] {
        assert_eq!(asb[event], plain(event));
    }
    assert_eq!(asb["PostToolUse"][0]["hooks"], plain("PostToolUse"));
    assert_eq!(asb["PreToolUse"][0]["hooks"][0]["command"], line("PreToolUse", EVENTS[0].1));
    let title = || agy_title_entry(WINDOWS_LAUNCHER, Windows);
    let command = format!("\"{WINDOWS_LAUNCHER}\" agent agy-title");
    assert_eq!(title().to_value(), json!({ "type": "command", "command": command, "enabled": true }));
    let other = r"C:\other\asb.cmd";
    for (launcher, hook, title_is) in
        [("", "installed", "installed"), (WINDOWS_LAUNCHER, "installed", "installed"), (other, "changed", "other")]
    {
        assert_eq!(state(json!({ "asb": asb }), launcher, Windows), hook);
        assert_eq!(title_state(title(), launcher, Windows), title_is);
    }
}

/// The home folder of agy is `USERPROFILE` on Windows and `HOME` elsewhere, when it is absolute; else the one of the account.
#[test]
fn agy_the_home_folder_is_the_one_of_each_system() {
    let env = |home: &str, profile: &str| env(&[("HOME", home), ("USERPROFILE", profile)]);
    let windows = r"C:\Users\Made Up";
    assert_eq!(agy_home(&env("/made-up", windows), Windows).unwrap(), windows);
    assert_eq!(agy_home(&env("/made-up", windows), Linux).unwrap(), "/made-up");
    let own = asb_core::platform::home_dir().unwrap();
    assert_eq!(agy_home(&env("/made-up", "relative"), Windows).unwrap(), own);
    assert_eq!(agy_home(&env("relative", windows), Linux).unwrap(), own);
}

#[test]
fn doctor_distinguishes_custom_titles_from_broken_settings_and_suggests_a_missing_hook() {
    use asb_core::hook_install::agy::{agy_hook_doctor, agy_title_status};
    let home = Home::new();
    let folder = home.dir.path().to_str().unwrap();
    let env = env(&[("HOME", folder), ("PATH", folder), ("ASB_INSTALLED_LAUNCHER", LAUNCHER)]);
    assert!(agy_hook_doctor(&env, Linux).unwrap().0.is_empty());
    home.stub("agy", "exit 0");
    fs::create_dir_all(Path::new(&home.title).parent().unwrap()).unwrap();
    for (settings, status, level) in [
        ("{}".into(), "not installed", "info"),
        ("{".into(), "invalid settings", "warn"),
        (r#"{"title":"custom"}"#.into(), "other", "info"),
        (json!({"title": agy_title_entry("/other/asb",Linux).to_value()}).to_string(), "other", "info"),
        (json!({"title": agy_title_entry(LAUNCHER,Linux).to_value()}).to_string(), "installed", "ok"),
    ] {
        fs::write(&home.title, settings).unwrap();
        assert_eq!(agy_title_status(&home.title, LAUNCHER, Linux), status);
        let (rows, advice) = agy_hook_doctor(&env, Linux).unwrap();
        assert_eq!(rows[2].level, level);
        assert_eq!(rows[2].text, format!("agy title: {status}"));
        assert_eq!(advice.last(), Some(&"  asb agent agy-hook install"));
    }
}
