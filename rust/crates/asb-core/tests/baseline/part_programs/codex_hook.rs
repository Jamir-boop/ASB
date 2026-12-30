//! `test/codex-hook.test.mjs` at the functions of the installer. The lines, the exit codes, and the refusals of `asb agent codex-hook` go with part 3B.

use asb_core::hook_install::MAX_SETTINGS_BYTES;
use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use asb_core::hook_install::codex::{HOOK, hook_targets};
use asb_core::hook_install::{HookAction, HookResult, phone_hook_launcher};
use asb_core::js;
use asb_core::platform::Platform;
use asb_core::safe_file::set_mode;
use asb_core::sources::AppSource;
use serde_json::{Value, json};

use super::{change_with, file_mode, read_json, tree};
use crate::support::{at, env, names, output_of};

const LAUNCHER: &str = "/opt/asb-test/bin/asb";
const LINUX: Platform = Platform::Linux;

fn item(matcher: &str, command: &str, timeout: u32) -> Value {
    json!({ "matcher": matcher, "hooks": [{ "type": "command", "command": command, "timeout": timeout }] })
}
fn entry() -> Value {
    item(".*", "/opt/asb-test/bin/asb agent codex-wait", 45)
}
fn old() -> Value {
    item(".*", "/opt/old asb agent codex-wait", 45)
}
fn theirs() -> Value {
    json!({ "matcher": "^Bash$", "hooks": [{ "type": "command", "command": "/opt/check" }] })
}
fn value(items: &[Value]) -> Value {
    json!({ "hooks": { "PermissionRequest": items } })
}

fn target(home: &tempfile::TempDir, name: &str, content: Option<&str>) -> (String, String) {
    let folder = at(home, name);
    let file = at(&folder, "hooks.json");
    fs::create_dir(&folder).unwrap();
    if let Some(content) = content {
        fs::write(&file, content).unwrap();
        set_mode(&file, 0o600).unwrap();
    }
    (folder, file)
}

fn install(folder: &str) -> &'static str {
    change_with(&HOOK, HookAction::Install, folder, LAUNCHER, LINUX)
}
fn remove(folder: &str) -> &'static str {
    change_with(&HOOK, HookAction::Remove, folder, "", LINUX)
}
fn status(folder: &str) -> &'static str {
    HOOK.status(&[folder.to_owned()], LAUNCHER, LINUX)[0].state
}

#[test]
fn codex_status_install_and_remove_on_an_explicit_home_with_exact_entry_and_mode_for_a_new_file() {
    let home = tempfile::tempdir().unwrap();
    let (folder, file) = target(&home, "codex-one", None);
    assert_eq!(status(&folder), "not installed");
    assert_eq!(install(&folder), "installed");
    assert_eq!(fs::read_to_string(&file).unwrap(), format!("{}\n", js::stringify_pretty(&value(&[entry()]))));
    assert_eq!(file_mode(&file), 0o600);
    assert_eq!(names(&folder), ["hooks.json"]);
    assert_eq!(status(&folder), "installed");
    assert_eq!(remove(&folder), "removed");
    assert_eq!(remove(&folder), "not installed");
}

#[test]
fn replacing_old_and_duplicate_codex_hooks_preserves_other_data_and_key_order_mode_and_first_backup_stay() {
    let home = tempfile::tempdir().unwrap();
    let their_hook = &theirs()["hooks"][0];
    let shared = |hooks: Value| json!({ "matcher": "Bash", "before": "keep", "hooks": hooks, "after": true });
    let empty = json!({ "matcher": "Other", "hooks": [] });
    let with_items = |items: Value| {
        js::stringify(
            &json!({ "one": 1, "hooks": { "SessionStart": [theirs()], "PermissionRequest": items, "Stop": [] }, "two": 2 }),
        )
    };
    let original = with_items(json!([empty, shared(json!([their_hook, old()["hooks"][0]])), entry(), theirs()]));
    let (folder, file) = target(&home, "codex-two", Some(&original));
    set_mode(&file, 0o664).unwrap();
    assert_eq!(status(&folder), "other launcher");
    let seen = RefCell::new(Vec::new());
    let note = |temporary: &Path| {
        seen.borrow_mut().push((temporary.parent().unwrap().to_owned(), file_mode(temporary)));
        Ok(())
    };
    let results = HOOK.change(HookAction::Install, std::slice::from_ref(&folder), LAUNCHER, LINUX, &note);
    assert_eq!(results, [HookResult { dir: folder.clone(), state: "installed" }]);
    let kept = shared(json!([their_hook]));
    assert_eq!(js::stringify(&read_json(&file)), with_items(json!([empty, entry(), kept, theirs()])));
    let backup = format!("{file}.asb-backup");
    assert_eq!(seen.into_inner(), [(folder.clone().into(), 0o664)]);
    assert_eq!([file_mode(&file), file_mode(&backup)], [0o664; 2]);
    assert_eq!(fs::read_to_string(&backup).unwrap(), original);
    let before = tree(&folder);
    assert_eq!(install(&folder), "unchanged");
    assert_eq!(tree(&folder), before);
    assert_eq!(remove(&folder), "removed");
    assert_eq!(js::stringify(&read_json(&file)), with_items(json!([empty, kept, theirs()])));
    assert_eq!(fs::read_to_string(&backup).unwrap(), original);
    assert_eq!(names(&folder), ["hooks.json", "hooks.json.asb-backup"]);
}

#[test]
fn codex_status_matches_the_command_matcher_timeout_and_number_of_asb_hooks() {
    let home = tempfile::tempdir().unwrap();
    let mut wrong_type = entry();
    wrong_type["hooks"][0]["type"] = "prompt".into();
    let command = "/opt/asb-test/bin/asb agent codex-wait";
    let cases = [
        (value(&[entry(), theirs()]), "installed"),
        (value(&[theirs(), wrong_type]), "not installed"),
        (value(&[old()]), "other launcher"),
        (value(&[item("^Bash$", command, 45)]), "other launcher"),
        (value(&[item(".*", command, 120)]), "other launcher"),
        (value(&[entry(), entry()]), "other launcher"),
    ];
    for (index, (input, state)) in cases.into_iter().enumerate() {
        let (folder, _) = target(&home, &format!("state-{index}"), Some(&js::stringify(&input)));
        assert_eq!(status(&folder), state, "{index}");
    }
}

#[test]
fn codex_status_accepts_any_launcher_if_none_is_set() {
    let home = tempfile::tempdir().unwrap();
    let (folder, _) = target(&home, "unknown-launcher", Some(&js::stringify(&value(&[old()]))));
    assert_eq!(HOOK.status(std::slice::from_ref(&folder), "", LINUX), [HookResult { dir: folder, state: "installed" }]);
}

#[test]
fn invalid_json_types_oversized_files_and_dangling_links_are_refused_without_exposing_contents() {
    let home = tempfile::tempdir().unwrap();
    let oversized = format!("{{}}{}", " ".repeat(MAX_SETTINGS_BYTES as usize - 1));
    let invalid = [
        "{\"made-up-secret\":",
        "[]",
        "null",
        "\"x\"",
        "{\"hooks\":[]}",
        "{\"hooks\":null}",
        "{\"hooks\":{\"PermissionRequest\":{}}}",
        &oversized,
    ];
    for (index, content) in invalid.into_iter().enumerate() {
        let (folder, file) = target(&home, &format!("invalid-{index}"), Some(content));
        assert_eq!([install(&folder), remove(&folder), status(&folder)], ["invalid settings"; 3], "{index}");
        assert!(fs::read_to_string(&file).unwrap() == content, "{index}");
        assert_eq!(names(&folder), ["hooks.json"]);
    }
    let (folder, file) = target(&home, "dangling", None);
    symlink(at(&home, "missing-file"), &file).unwrap();
    assert_eq!(install(&folder), "invalid settings");
    assert!(fs::symlink_metadata(&file).unwrap().is_symlink());
    assert_eq!(names(&folder), ["hooks.json"]);
}

/// The refusal of a quote or a control character is in the command (part 3B).
#[test]
fn shell_characters_are_quoted() {
    let home = tempfile::tempdir().unwrap();
    let launcher = at(&home, "asb & $shell");
    fs::write(&launcher, "#!/bin/sh\nprintf \"%s\\n\" \"$@\"\n").unwrap();
    set_mode(&launcher, 0o755).unwrap();
    let (folder, file) = target(&home, "quoted", None);
    assert_eq!(change_with(&HOOK, HookAction::Install, &folder, &launcher, LINUX), "installed");
    let settings = read_json(&file);
    let command = settings["hooks"]["PermissionRequest"][0]["hooks"][0]["command"].as_str().unwrap();
    assert_eq!(command, format!("'{launcher}' agent codex-wait"));
    let output = output_of(std::process::Command::new("/bin/sh").args(["-c", command]).current_dir(&home)).unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "agent\ncodex-wait\n");
}

/// The texts and the exit codes of the command are for part 3B.
#[test]
fn install_refuses_a_missing_home() {
    let home = tempfile::tempdir().unwrap();
    for launcher in ["", "relative/asb"] {
        assert_eq!(phone_hook_launcher(&env(&[("ASB_INSTALLED_LAUNCHER", launcher)]), LINUX).unwrap(), "");
    }
    let missing = at(&home, "absent");
    assert_eq!(install(&missing), "not found");
    assert!(names(&home).is_empty());
}

/// No baseline test of its own: the engine lists the enabled Codex folders once each, in the form of `path.resolve`.
#[test]
fn the_codex_targets_are_the_enabled_absolute_folders_once() {
    let source = |provider: &str, folder: Value, enabled: Value| {
        AppSource::from_fields(&json!({ "provider": provider, "dataDir": folder, "enabled": enabled }))
    };
    let sources = [
        source("codex", json!("/b/.codex/"), json!(true)),
        source("codex", json!("/a/../b/.codex"), json!(true)),
        source("codex", json!("/off"), json!(false)),
        source("codex", json!("/off"), json!(1)),
        source("codex", json!("relative"), json!(true)),
        source("codex", json!(7), json!(true)),
        source("pi", json!("/pi"), json!(true)),
        source("codex", json!("/a"), json!(true)),
    ];
    assert_eq!(hook_targets(&sources), ["/b/.codex", "/a"]);
}
