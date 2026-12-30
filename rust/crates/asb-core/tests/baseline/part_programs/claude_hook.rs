//! `test/claude-hook.test.mjs` at the functions of the installer. The lines, the exit codes, and `--json` of `asb agent claude-hook` go with part 3B.

use asb_core::hook_install::MAX_SETTINGS_BYTES;
use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::Path;

use asb_core::hook_install::claude::{HOOK, HOOK_TIMEOUT, hook_targets};
use asb_core::hook_install::{HookAction, HookResult, home_form, phone_hook_launcher, read_hook_targets};
use asb_core::js::{self, Lossless};
use asb_core::platform::Platform;
use asb_core::safe_file::set_mode;
use serde_json::{Value, json};

use super::{change_with, file_mode, read_json, tree};
use crate::support::{at, env, names, output_of};

const LAUNCHER: &str = "/opt/asb-test/bin/asb";
const COMMAND: &str = "/opt/asb-test/bin/asb agent claude-wait";
const LINUX: Platform = Platform::Linux;

fn item(matcher: &str, command: &str, timeout: Option<u32>) -> Value {
    let mut hook = json!({ "type": "command", "command": command });
    if let Some(timeout) = timeout {
        hook["timeout"] = timeout.into();
    }
    json!({ "matcher": matcher, "hooks": [hook] })
}
fn entry() -> Value {
    item("*", COMMAND, Some(HOOK_TIMEOUT))
}
/// The entry of the last version: questions only.
fn questions() -> Value {
    item("AskUserQuestion", COMMAND, Some(HOOK_TIMEOUT))
}
fn old() -> Value {
    item("AskUserQuestion", "/old/place/asb agent claude-wait", Some(900))
}
fn bash() -> Value {
    item("Bash", "/usr/local/bin/check-bash", None)
}
fn ask_other() -> Value {
    item("AskUserQuestion", "/usr/local/bin/notify-question", Some(30))
}
fn theirs() -> Value {
    item("*", "/usr/local/bin/audit-all", None)
}

fn requests(items: &[Value]) -> Value {
    json!({ "hooks": { "PermissionRequest": items } })
}

/// The value with other hooks in `hook`.
fn with_hooks(item: &Value, hooks: &[&Value]) -> Value {
    let mut item = item.clone();
    item["hooks"] = json!(hooks);
    item
}

fn target(base: &tempfile::TempDir, name: &str, settings: Option<&str>) -> String {
    let folder = at(base, name);
    fs::create_dir_all(&folder).unwrap();
    if let Some(settings) = settings {
        fs::write(at(&folder, "settings.json"), settings).unwrap();
        set_mode(at(&folder, "settings.json"), 0o600).unwrap();
    }
    folder
}

fn target_value(base: &tempfile::TempDir, name: &str, settings: &Value) -> String {
    target(base, name, Some(&js::stringify_pretty(settings)))
}

fn change(action: HookAction, folder: &str) -> &'static str {
    change_with(&HOOK, action, folder, LAUNCHER, LINUX)
}
fn install(folder: &str) -> &'static str {
    change(HookAction::Install, folder)
}
fn remove(folder: &str) -> &'static str {
    // The command gives no launcher for a removal.
    change_with(&HOOK, HookAction::Remove, folder, "", LINUX)
}
fn status(folder: &str) -> &'static str {
    HOOK.status(&[folder.to_owned()], LAUNCHER, LINUX)[0].state
}
fn read(folder: &str) -> Value {
    read_json(at(folder, "settings.json"))
}

#[test]
fn install_makes_a_missing_settings_file_with_mode_0600_and_only_the_hook_entry() {
    let home = tempfile::tempdir().unwrap();
    let config = target(&home, "claude-a", None);
    assert_eq!(install(&config), "installed");
    let text = format!("{}\n", js::stringify_pretty(&requests(&[entry()])));
    assert_eq!(fs::read_to_string(at(&config, "settings.json")).unwrap(), text);
    assert_eq!(file_mode(at(&config, "settings.json")), 0o600);
    assert_eq!(names(&config), ["settings.json"]);
    assert_eq!(remove(&config), "removed");
    let home_folder = home.path().to_str().unwrap();
    assert_eq!(home_form(&config, home_folder), "~/claude-a");
    assert_eq!(home_form(home_folder, home_folder), "~");
    assert_eq!(home_form(&format!("{home_folder}-2"), home_folder), format!("{home_folder}-2"));
}

#[test]
fn install_on_an_empty_object_on_other_hooks_and_keys_and_on_an_old_entry_a_second_install_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let empty = target(&home, "empty", Some("{}"));
    let mut other = json!({ "model": "made-up", "env": { "MADE_UP": "value" },
        "hooks": { "PreToolUse": [bash()], "PermissionRequest": [bash(), ask_other()] }, "permissions": { "allow": ["Read"] } });
    let others = target_value(&home, "others", &other);
    let old_folder = target_value(&home, "old", &requests(&[bash(), old(), ask_other()]));
    assert_eq!(status(&old_folder), "other launcher");
    for config in [&empty, &others, &old_folder] {
        assert_eq!(install(config), "installed");
    }
    assert_eq!(read(&empty), requests(&[entry()]));
    assert_eq!(fs::read_to_string(at(&empty, "settings.json.asb-backup")).unwrap(), "{}");
    let original = other.clone();
    other["hooks"]["PermissionRequest"] = json!([bash(), ask_other(), entry()]);
    assert_eq!(js::stringify(&read(&others)), js::stringify(&other));
    assert_eq!(read(&old_folder), requests(&[bash(), entry(), ask_other()]));
    let before = tree(&others);
    assert_eq!(install(&others), "unchanged");
    assert_eq!(tree(&others), before);
    assert_eq!(read_json(at(&others, "settings.json.asb-backup")), original);
}

#[test]
fn hook_state_for_the_new_entry_the_questions_only_entry_both_and_the_wrong_matcher_timeout_or_launcher() {
    let state_with =
        |command: &str, items: &[Value]| HOOK.hook_state(Some(&requests(items).into()), command, Platform::Linux);
    let state = |items: &[Value]| state_with(COMMAND, items);
    let changed = |item: Value, key: &str, value: Value| {
        let mut item = item;
        item["hooks"][0][key] = value;
        item
    };
    let bash_matcher = item("Bash", COMMAND, Some(HOOK_TIMEOUT));
    assert_eq!(state(&[entry()]), "installed");
    assert_eq!(state(&[questions()]), "installed (questions only)");
    assert_eq!(state(&[questions(), entry()]), "other launcher");
    assert_eq!(state(&[bash_matcher]), "other launcher");
    assert_eq!(state(&[changed(entry(), "timeout", json!(900))]), "other launcher");
    assert_eq!(state(&[changed(questions(), "timeout", json!(900))]), "other launcher");
    assert_eq!(state(&[old()]), "other launcher");
    assert_eq!(state(&[changed(entry(), "command", json!("/old/place/asb agent claude-wait"))]), "other launcher");
    assert_eq!(state(&[bash(), theirs(), entry(), ask_other()]), "installed");
    assert_eq!(state(&[theirs(), questions()]), "installed (questions only)");
    assert_eq!(state(&[theirs(), bash()]), "not installed");
    // Without a launcher (the engine) any launcher counts, for both forms.
    assert_eq!(state_with("", &[old()]), "other launcher");
    let elsewhere = changed(questions(), "command", json!("/x/asb agent claude-wait"));
    assert_eq!(state_with("", &[elsewhere]), "installed (questions only)");
    // Our hook inside a third-party entry is ours too: install moves it to our entry and keeps theirs; remove keeps theirs.
    let (their_hook, our_hook, question_hook) = (&theirs()["hooks"][0], &entry()["hooks"][0], &questions()["hooks"][0]);
    assert_eq!(state(&[with_hooks(&theirs(), &[their_hook, our_hook])]), "installed");
    let inside = with_hooks(&questions(), &[their_hook, question_hook]);
    assert_eq!(state(std::slice::from_ref(&inside)), "installed (questions only)");
    let kept = with_hooks(&inside, &[their_hook]);
    let installed =
        HOOK.installed_value(Some(&requests(&[bash(), inside.clone()]).into()), COMMAND, Platform::Linux).to_value();
    assert_eq!(installed, requests(&[bash(), entry(), kept.clone()]));
    let removed = HOOK.removed_value(Some(&requests(&[bash(), inside, entry()]).into())).unwrap().to_value();
    assert_eq!(removed, requests(&[bash(), kept]));
}

#[test]
fn install_replaces_the_questions_only_entry_in_place_once_with_the_backup_and_the_mode_status_and_remove_know_both_forms()
 {
    let home = tempfile::tempdir().unwrap();
    let value =
        |items: Value| json!({ "model": "made-up", "hooks": { "PreToolUse": [bash()], "PermissionRequest": items } });
    let first = value(json!([bash(), questions(), theirs(), ask_other()]));
    let config = target_value(&home, "questions", &first);
    set_mode(at(&config, "settings.json"), 0o640).unwrap();
    assert_eq!(status(&config), "installed (questions only)");
    assert_eq!(install(&config), "installed");
    assert_eq!(read(&config), value(json!([bash(), entry(), theirs(), ask_other()])));
    assert_eq!(read_json(at(&config, "settings.json.asb-backup")), first);
    assert_eq!(file_mode(at(&config, "settings.json")), 0o640);
    let before = tree(&config);
    assert_eq!(install(&config), "unchanged");
    assert_eq!(tree(&config), before);
    assert_eq!(remove(&config), "removed");
    assert_eq!(read(&config), value(json!([bash(), theirs(), ask_other()])));
    // remove with the old form alone and with both forms.
    for (name, list) in [("old-only", vec![questions(), theirs()]), ("both", vec![questions(), theirs(), entry()])] {
        let other = target_value(&home, name, &requests(&list));
        assert_eq!(remove(&other), "removed");
        assert_eq!(read(&other), requests(&[theirs()]));
    }
    // Both forms: install leaves one entry at the place of the first.
    let both = target_value(&home, "both-install", &requests(&[bash(), questions(), theirs(), entry()]));
    assert_eq!(status(&both), "other launcher");
    assert_eq!(install(&both), "installed");
    assert_eq!(read(&both), requests(&[bash(), entry(), theirs()]));
    // A third-party `*` entry beside: ours goes in as its own entry, and remove leaves theirs.
    let beside = target_value(&home, "beside", &requests(&[theirs()]));
    assert_eq!(install(&beside), "installed");
    assert_eq!(read(&beside), requests(&[theirs(), entry()]));
    assert_eq!(remove(&beside), "removed");
    assert_eq!(read(&beside), requests(&[theirs()]));
}

#[test]
fn invalid_json_and_wrong_types_are_refused_the_file_and_the_dir_stay_as_they_are() {
    let home = tempfile::tempdir().unwrap();
    let texts = [
        "{bad",
        "[]",
        "null",
        "\"x\"",
        "{\"hooks\":[]}",
        "{\"hooks\":{\"PermissionRequest\":{}}}",
        "{\"hooks\":null}",
        // No baseline case: a byte order mark, and a null list.
        "\u{feff}{}",
        "{\"hooks\":{\"PermissionRequest\":null}}",
    ];
    for (index, text) in texts.into_iter().enumerate() {
        let config = target(&home, &format!("bad-{index}"), Some(text));
        let before = tree(&config);
        for result in [install(&config), remove(&config), status(&config)] {
            assert_eq!(result, "invalid settings", "{text}");
        }
        assert_eq!(tree(&config), before, "{text}");
    }
}

/// The results have only fixed texts, so no content can be in them. The lines of the command are for part 3B.
#[test]
fn no_settings_content_and_no_json_parse_message_reach_a_result() {
    let home = tempfile::tempdir().unwrap();
    let marker = "MADE-UP-SECRET-7f3a";
    let broken = target(&home, "broken", Some(&format!("{{\"env\":{{\"API_KEY\":\"{marker}")));
    let wrong = json!({ "env": { "API_KEY": marker }, "hooks": { "PermissionRequest": format!("{marker}-broken") } });
    let wrong = target_value(&home, "wrong", &wrong);
    for config in [broken, wrong] {
        assert_eq!([install(&config), remove(&config), status(&config)], ["invalid settings"; 3]);
    }
}

#[test]
fn install_and_remove_change_our_hook_objects_not_whole_items_two_of_our_entries_leave_one() {
    let home = tempfile::tempdir().unwrap();
    let log = json!({ "type": "command", "command": "/usr/local/bin/log-question" });
    let shared = with_hooks(&questions(), &[&log, &old()["hooks"][0]]);
    let kept = with_hooks(&shared, &[&log]);
    let config = target_value(&home, "shared", &requests(&[bash(), shared, old()]));
    assert_eq!(install(&config), "installed");
    assert_eq!(read(&config), requests(&[bash(), entry(), kept.clone()]));
    assert_eq!(remove(&config), "removed");
    assert_eq!(read(&config), requests(&[bash(), kept]));
    let twice = target_value(&home, "twice", &requests(&[entry(), ask_other(), entry()]));
    assert_eq!(status(&twice), "other launcher");
    assert_eq!(install(&twice), "installed");
    assert_eq!(read(&twice), requests(&[entry(), ask_other()]));
}

#[test]
fn install_then_remove_gives_back_the_parsed_value_of_a_file_with_the_key_shape_of_a_real_one_the_backup_is_made_once()
{
    let home = tempfile::tempdir().unwrap();
    let mut value = json!({});
    for index in 0..18 {
        let own = json!({ "nested": [index, true, null] });
        value[format!("key{index}")] = if index % 3 == 0 { own } else { format!("made-up-{index}").into() };
    }
    value["env"] = json!({ "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/made-up", "ANTHROPIC_AUTH_TOKEN": "made-up-token", "OTHER": "1" });
    value["hooks"] = json!({ "PreToolUse": [bash()] });
    let text = js::stringify(&value);
    let config = target_value(&home, "shape", &value);
    assert_eq!(install(&config), "installed");
    let mut installed = value.clone();
    installed["hooks"]["PermissionRequest"] = json!([entry()]);
    assert_eq!(js::stringify(&read(&config)), js::stringify(&installed));
    let backup = at(&config, "settings.json.asb-backup");
    let first = fs::metadata(&backup).unwrap().modified().unwrap();
    assert_eq!(remove(&config), "removed");
    assert_eq!(js::stringify(&read(&config)), text);
    assert_eq!(install(&config), "installed");
    assert_eq!(js::stringify(&read_json(&backup)), text);
    assert_eq!(fs::metadata(&backup).unwrap().modified().unwrap(), first);
}

#[test]
fn remove_deletes_only_our_entries_and_only_the_containers_that_became_empty_because_of_it() {
    let home = tempfile::tempdir().unwrap();
    let cases = [
        (requests(&[old()]), json!({}), "removed"),
        (
            json!({ "hooks": { "PermissionRequest": [entry()], "PreToolUse": [bash()] } }),
            json!({ "hooks": { "PreToolUse": [bash()] } }),
            "removed",
        ),
        (
            json!({ "a": 1, "hooks": { "PermissionRequest": [bash(), entry(), ask_other()] } }),
            json!({ "a": 1, "hooks": { "PermissionRequest": [bash(), ask_other()] } }),
            "removed",
        ),
        (requests(&[]), requests(&[]), "not installed"),
        (json!({ "hooks": {} }), json!({ "hooks": {} }), "not installed"),
        (requests(&[bash()]), requests(&[bash()]), "not installed"),
    ];
    for (index, (before, after, result)) in cases.into_iter().enumerate() {
        let config = target_value(&home, &format!("case-{index}"), &before);
        let listing = tree(&config);
        assert_eq!(remove(&config), result, "{index}");
        assert_eq!(read(&config), after);
        if result == "not installed" {
            assert_eq!(tree(&config), listing);
        }
    }
    let missing = target(&home, "missing", None);
    assert_eq!(remove(&missing), "not installed");
    assert!(names(&missing).is_empty());
}

#[test]
fn status_reports_each_state() {
    let home = tempfile::tempdir().unwrap();
    let cases = [
        (target_value(&home, "p-installed", &requests(&[entry()])), "installed"),
        (target_value(&home, "p-none", &requests(&[ask_other()])), "not installed"),
        (target(&home, "p-missing", None), "not installed"),
        (target_value(&home, "p-other", &requests(&[old()])), "other launcher"),
        (target_value(&home, "p-timeout", &requests(&[item("*", COMMAND, Some(900))])), "other launcher"),
        (target(&home, "p-invalid", Some("{")), "invalid settings"),
        (at(&home, "p-absent"), "not found"),
    ];
    let folders: Vec<_> = cases.iter().map(|(folder, _)| folder.clone()).collect();
    let wanted = cases.map(|(dir, state)| HookResult { dir, state });
    assert_eq!(HOOK.status(&folders, LAUNCHER, LINUX), wanted);
    let absent = at(&home, "p-absent");
    assert_eq!(install(&absent), "not found");
    assert!(!Path::new(&absent).exists());
}

/// The refusal of the command is for part 3B.
#[test]
fn without_asb_installed_launcher_there_is_no_launcher() {
    let launcher = |value: &str| phone_hook_launcher(&env(&[("ASB_INSTALLED_LAUNCHER", value)]), LINUX).unwrap();
    assert_eq!(phone_hook_launcher(&env(&[]), LINUX).unwrap(), "");
    assert_eq!(launcher("relative/asb"), "");
    assert_eq!(launcher(LAUNCHER), LAUNCHER);
}

/// The list of the engine (`GET /api/phone`) is for part 2E.
#[test]
fn the_targets_are_the_enabled_claude_profiles_of_the_asb_sources() {
    let home = tempfile::tempdir().unwrap();
    let first = target(&home, "profile-one", None);
    let second = target_value(&home, "profile-two", &requests(&[entry()]));
    let off = target(&home, "profile-off", None);
    let transcripts = target(&home, "profile-transcripts", None);
    let source = |(index, (id, folder, enabled)): (usize, (&str, String, bool))| {
        json!({ "id": id, "provider": "claude-desktop-code", "label": format!("Claude {index}"),
            "dataDir": at(&home, &format!("claude-app-{index}")), "projectsDir": folder, "launcher": "", "enabled": enabled })
    };
    let profiles = [
        ("claude-desktop-code", at(&first, "projects"), true),
        ("claude-two", at(&second, "projects"), true),
        ("claude-off", at(&off, "projects"), false),
        ("claude-four", at(&transcripts, "transcripts"), true),
    ];
    let codex = json!({ "id": "codex", "provider": "codex", "label": "Codex", "dataDir": at(&home, ".codex"), "launcher": "", "enabled": true });
    let sources: Vec<_> = [codex].into_iter().chain(profiles.into_iter().enumerate().map(source)).collect();
    fs::create_dir_all(at(&home, "config/asb")).unwrap();
    let file = at(&home, "config/asb/sources.json");
    fs::write(&file, js::stringify(&json!({ "version": 1, "sources": sources }))).unwrap();
    let folder = home.path().to_str().unwrap();
    let mut variables = env(&[("HOME", folder), ("XDG_CONFIG_HOME", &at(&home, "config"))]);
    for config in [None, Some(&off)] {
        if let Some(config) = config {
            variables.insert("CLAUDE_CONFIG_DIR".into(), config.clone());
        }
        let folders = read_hook_targets(&variables, LINUX, hook_targets).unwrap();
        assert_eq!(folders, [first.clone(), second.clone()]);
        let states: Vec<_> = HOOK.status(&folders, LAUNCHER, LINUX).into_iter().map(|result| result.state).collect();
        assert_eq!(states, ["not installed", "installed"]);
    }
    let results = HOOK.change(HookAction::Install, &[first, second], LAUNCHER, LINUX, &|_| Ok(()));
    assert_eq!(results.iter().map(|result| result.state).collect::<Vec<_>>(), ["installed", "unchanged"]);
    assert!(names(&off).is_empty() && names(&transcripts).is_empty());
}

#[test]
fn targets_that_share_one_real_file_through_a_link_get_one_write_and_one_backup_a_dangling_link_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let linked = target(&home, "linked", None);
    let real = target_value(&home, "real", &json!({ "model": "made-up" }));
    symlink(at(&real, "settings.json"), at(&linked, "settings.json")).unwrap();
    let folders = [linked.clone(), real.clone()];
    let writes = RefCell::new(0);
    let count = |_: &Path| {
        *writes.borrow_mut() += 1;
        Ok(())
    };
    let results = HOOK.change(HookAction::Install, &folders, LAUNCHER, LINUX, &count);
    assert_eq!(results, folders.clone().map(|dir| HookResult { dir, state: "installed" }));
    assert_eq!(writes.into_inner(), 1);
    assert_eq!(fs::read_link(at(&linked, "settings.json")).unwrap().to_str(), Some(&*at(&real, "settings.json")));
    assert_eq!(read(&real), json!({ "model": "made-up", "hooks": { "PermissionRequest": [entry()] } }));
    assert_eq!(names(&real), ["settings.json", "settings.json.asb-backup"]);
    assert_eq!(names(&linked), ["settings.json"]);
    assert_eq!(HOOK.status(&folders, LAUNCHER, LINUX), folders.map(|dir| HookResult { dir, state: "installed" }));
    // No baseline case: two names of one folder with no file yet also get one write.
    let fresh = target(&home, "fresh", None);
    symlink(&fresh, at(&home, "alias")).unwrap();
    let both = [fresh.clone(), at(&home, "alias")];
    let results = HOOK.change(HookAction::Install, &both, LAUNCHER, LINUX, &|_| Ok(()));
    assert_eq!(results, both.map(|dir| HookResult { dir, state: "installed" }));
    assert_eq!(names(&fresh), ["settings.json"]);
    let dangling = target(&home, "dangling", None);
    symlink(at(&home, "nowhere/settings.json"), at(&dangling, "settings.json")).unwrap();
    assert_eq!([install(&dangling), remove(&dangling), status(&dangling)], ["invalid settings"; 3]);
    assert_eq!(names(&dangling), ["settings.json"]);
    assert!(!Path::new(&at(&home, "nowhere")).exists());
}

/// No baseline case: `fs.realpath` of Node.js gives a text, so it names another file here. Nothing is written.
#[cfg(target_os = "linux")]
#[test]
fn a_link_to_a_real_path_that_is_not_utf_8_is_refused() {
    use std::os::unix::ffi::OsStrExt as _;

    let home = tempfile::tempdir().unwrap();
    let real = home.path().join(std::ffi::OsStr::from_bytes(b"real-\xff"));
    fs::create_dir(&real).unwrap();
    fs::write(real.join("settings.json"), "{}").unwrap();
    let linked = target(&home, "linked", None);
    symlink(real.join("settings.json"), at(&linked, "settings.json")).unwrap();
    assert_eq!([install(&linked), remove(&linked), status(&linked)], ["invalid settings"; 3]);
    assert_eq!(fs::read_to_string(real.join("settings.json")).unwrap(), "{}");
    assert!(!real.join("settings.json.asb-backup").exists());
}

/// The umask of the test run applies.
#[test]
fn under_umask_022_the_temporary_file_the_final_file_and_the_backup_keep_mode_0600() {
    let home = tempfile::tempdir().unwrap();
    for wanted in [0o600, 0o664] {
        let config = target_value(&home, &format!("modes-{wanted}"), &json!({ "model": "made-up" }));
        set_mode(at(&config, "settings.json"), wanted).unwrap();
        let seen = RefCell::new(Vec::new());
        let note = |file: &Path| {
            seen.borrow_mut().push((file.parent().unwrap().to_str().unwrap().to_owned(), file_mode(file)));
            Ok(())
        };
        let results = HOOK.change(HookAction::Install, std::slice::from_ref(&config), LAUNCHER, LINUX, &note);
        assert_eq!(results[0].state, "installed");
        assert_eq!(seen.into_inner(), [(config.clone(), wanted)]);
        assert_eq!(file_mode(at(&config, "settings.json")), wanted);
        assert_eq!(file_mode(at(&config, "settings.json.asb-backup")), wanted);
        assert_eq!(names(&config), ["settings.json", "settings.json.asb-backup"]);
    }
}

#[test]
fn the_written_command_runs_the_launcher_for_every_install_path_also_with_shell_characters() {
    let home = tempfile::tempdir().unwrap();
    let folders = [
        "a$HOME",
        "r&d",
        "semi;colon",
        "paren(x)",
        "back`tick",
        "pipe|x",
        "gt>x",
        "it's",
        "sp ace",
        "star*",
        "hash#",
        "tilde~",
    ];
    for (index, name) in folders.into_iter().enumerate() {
        let bin = at(&home, &format!("bin/{name}"));
        fs::create_dir_all(&bin).unwrap();
        let launcher = at(&bin, "asb");
        fs::write(&launcher, "#!/bin/sh\nprintf \"%s\\n\" \"$@\"\n").unwrap();
        set_mode(&launcher, 0o755).unwrap();
        let config = target_value(&home, &format!("c-{index}"), &json!({ "model": "made-up" }));
        assert_eq!(change_with(&HOOK, HookAction::Install, &config, &launcher, LINUX), "installed", "{name}");
        let command =
            read(&config)["hooks"]["PermissionRequest"][0]["hooks"][0]["command"].as_str().unwrap().to_owned();
        let work = target(&home, &format!("work-{index}"), None);
        let mut shell = std::process::Command::new("/bin/sh");
        let output = output_of(shell.args(["-c", &command]).current_dir(&work)).unwrap();
        assert!(output.status.success(), "{name}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "agent\nclaude-wait\n", "{name}");
        assert!(names(&work).is_empty(), "{name}");
        assert_eq!(HOOK.status(&[config], &launcher, LINUX)[0].state, "installed", "{name}");
    }
}

#[test]
fn a_write_between_the_read_and_the_rename_changes_nothing_and_asks_for_a_new_run() {
    let home = tempfile::tempdir().unwrap();
    let config = target(&home, "race", None);
    let file = at(&config, "settings.json");
    let append = |_: &Path| OpenOptions::new().append(true).open(&file)?.write_all(b" ");
    for (action, value) in
        [(HookAction::Install, json!({ "model": "made-up" })), (HookAction::Remove, requests(&[entry()]))]
    {
        fs::write(&file, js::stringify(&value)).unwrap();
        let before = fs::read_to_string(&file).unwrap();
        let results = HOOK.change(action, std::slice::from_ref(&config), LAUNCHER, LINUX, &append);
        assert_eq!(results[0].state, "settings changed");
        assert_eq!(fs::read_to_string(&file).unwrap(), format!("{before} "));
        assert_eq!(names(&config), ["settings.json"]);
    }
}

/// No baseline test: a folder with no write right gives a fixed result and stays as it is.
#[test]
fn a_failed_write_gives_a_fixed_result() {
    if rustix::process::getuid().is_root() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    for text in [None, Some("{}")] {
        let config = target(&home, &format!("closed-{}", text.is_some()), text);
        set_mode(&config, 0o500).unwrap();
        assert_eq!(install(&config), "cannot write");
        assert_eq!(names(&config).len(), usize::from(text.is_some()));
        set_mode(&config, 0o700).unwrap();
    }
}

/// No baseline test: the settings of the user keep their key order, their number forms, and half an emoji. JavaScript puts a key that is an integer
/// first and rounds a large integer (kept from 1.26.0), and it writes bytes that are not UTF-8 as U+FFFD.
#[test]
fn the_other_settings_keep_their_values_as_in_javascript() {
    let value = js::parse_lossless(
        r#"{"b":1.50,"7":"\ud83d","n":12345678901234567890,"hooks":{"z":-0,"1":[1e400]},"a":"\udc00é"}"#,
    )
    .unwrap();
    let installed = HOOK.installed_value(Some(&value), "x agent claude-wait", LINUX);
    let entry = r#"{"matcher":"*","hooks":[{"type":"command","command":"x agent claude-wait","timeout":21600}]}"#;
    assert_eq!(
        js::stringify_lossless(&installed),
        format!(
            r#"{{"7":"\ud83d","b":1.5,"n":12345678901234567000,"hooks":{{"1":[null],"z":0,"PermissionRequest":[{entry}]}},"a":"\udc00é"}}"#
        )
    );
    let removed: Lossless = HOOK.removed_value(Some(&installed)).unwrap();
    assert_eq!(js::stringify_lossless(&removed), js::stringify_lossless(&value));
    let home = tempfile::tempdir().unwrap();
    let config = target(&home, "bytes", None);
    fs::write(at(&config, "settings.json"), b"{\"a\":\"\xff\xe2\x82\"}").unwrap();
    assert_eq!(install(&config), "installed");
    assert_eq!(read(&config)["a"], "\u{fffd}\u{fffd}");
}

/// The limit of 4 MiB counts the bytes of the file.
#[test]
fn a_file_above_4_mib_is_refused() {
    let home = tempfile::tempdir().unwrap();
    for (size, wanted) in [(MAX_SETTINGS_BYTES, "not installed"), (MAX_SETTINGS_BYTES + 1, "invalid settings")] {
        let config = target(&home, &format!("size-{size}"), Some(&format!("{{}}{}", " ".repeat(size as usize - 2))));
        assert_eq!(status(&config), wanted);
    }
}
