//! The installer tests of `test/mcode-hook.test.mjs` and `test/mcode-windows.test.mjs`.

use std::fs;

use asb_core::hook_install::HookAction::{self, Install, Remove};
use asb_core::hook_install::mcode::{change_mcode_hook, mcode_hook_status};
use asb_core::platform::Platform::{self, Linux, Windows};
use serde_json::{Value, json};

use super::read_json;
use crate::support::at;

const LAUNCHER: &str = "/opt/made-up/bin/asb";
const WINDOWS_LAUNCHER: &str = r"C:\Users\made-up\AppData\Roaming\npm\asb.cmd";
const EVENTS: [&str; 7] =
    ["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "Stop", "SessionEnd"];

fn change(action: HookAction, file: &str, launcher: &str, platform: Platform) -> &'static str {
    change_mcode_hook(action, file, launcher, platform, &|_| Ok(()))
}

fn install(file: &str) -> &'static str {
    change(Install, file, LAUNCHER, Linux)
}

fn status(file: &str) -> &'static str {
    mcode_hook_status(file, LAUNCHER, Linux)
}

/// The group of the user's own command.
fn group(matcher: &str, command: &str) -> Value {
    json!({ "matcher": matcher, "hooks": [{ "type": "command", "command": command }] })
}

fn file_with(folder: &tempfile::TempDir, name: &str, value: &Value) -> String {
    let file = at(folder, name);
    fs::write(&file, value.to_string()).unwrap();
    file
}

#[test]
fn mcode_install_appends_to_the_hook_groups_of_the_user_and_a_removal_keeps_enabled() {
    let folder = tempfile::tempdir().unwrap();
    let hooks = json!({ "Stop": [group("*", "notify-send done")], "PreToolUse": [group("Bash", "/usr/local/bin/made-up-check")] });
    let foreign = json!({ "description": "made-up", "hooks": hooks });
    let file = file_with(&folder, "hooks.json", &foreign);
    assert_eq!(install(&file), "installed");
    let installed = read_json(&file);
    for event in ["Stop", "PreToolUse"] {
        assert_eq!(installed["hooks"][event][0], hooks[event][0]);
        let command = format!("'{LAUNCHER}' agent mcode-hook {event}");
        assert_eq!(installed["hooks"][event][1]["hooks"][0]["command"], command);
    }
    // mcode 0.8.9 runs no user hook without a top-level `"enabled": true`.
    assert_eq!(json!([installed["description"], installed["enabled"]]), json!(["made-up", true]));
    assert_eq!((status(&file), install(&file)), ("installed", "unchanged"));
    assert_eq!(change(Remove, &file, "", Linux), "removed");
    // The user's own hooks may need `enabled`, so a removal keeps it.
    assert_eq!(read_json(&file), json!({ "description": "made-up", "hooks": hooks, "enabled": true }));
}

#[test]
fn mcode_handlers_without_enabled_are_changed_and_an_install_turns_user_hooks_on() {
    let folder = tempfile::tempdir().unwrap();
    for (name, enabled) in [("absent.json", None), ("off.json", Some(json!(false)))] {
        let file = file_with(&folder, name, &json!({ "enabled": true, "hooks": {} }));
        assert_eq!(install(&file), "installed");
        let mut old = read_json(&file);
        old.as_object_mut().unwrap().shift_remove("enabled");
        if let Some(enabled) = enabled {
            old["enabled"] = enabled;
        }
        fs::write(&file, old.to_string()).unwrap();
        assert_eq!((status(&file), mcode_hook_status(&file, "", Linux)), ("changed", "changed"));
        assert_eq!(install(&file), "installed");
        assert_eq!((&read_json(&file)["enabled"], status(&file)), (&json!(true), "installed"));
    }
    // A file with no ASB handler stays not installed, also with user hooks turned off.
    let user = json!({ "enabled": false, "hooks": { "Stop": [group("*", "notify-send done")] } });
    assert_eq!(mcode_hook_status(&file_with(&folder, "user.json", &user), "", Linux), "not installed");
}

#[test]
fn mcode_a_file_without_a_hooks_object_is_never_written_and_other_keys_stay() {
    let folder = tempfile::tempdir().unwrap();
    let flat = json!({ "description": "made-up", "Stop": [group("*", "notify-send done")] });
    let file = file_with(&folder, "flat.json", &flat);
    let states = [install(&file), change(Remove, &file, LAUNCHER, Linux), mcode_hook_status(&file, "", Linux)];
    assert_eq!(states, ["invalid settings"; 3]);
    assert_eq!(fs::read_to_string(&file).unwrap(), flat.to_string());
    let off = file_with(&folder, "enabled.json", &json!({ "enabled": false, "description": "made-up", "hooks": {} }));
    let absent = at(&folder, "new.json");
    assert_eq!((install(&off), install(&absent)), ("installed", "installed"));
    let keys = |file: &str| read_json(file).as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&off), ["enabled", "description", "hooks"]);
    assert_eq!(json!([read_json(&off)["enabled"], read_json(&off)["description"]]), json!([true, "made-up"]));
    assert_eq!(keys(&absent), ["hooks", "enabled"]);
}

#[test]
fn mcode_a_windows_install_writes_the_line_for_cmd_exe_and_the_status_checks_it() {
    let folder = tempfile::tempdir().unwrap();
    let windows = |action, file: &str| change(action, file, WINDOWS_LAUNCHER, Windows);
    let status = |file: &str, launcher: &str| mcode_hook_status(file, launcher, Windows);
    let user = json!({ "Stop": [group("*", "made-up-notify")] });
    let file = file_with(&folder, "hooks.json", &json!({ "hooks": user }));
    assert_eq!(windows(Install, &file), "installed");
    let hooks = read_json(&file)["hooks"].clone();
    assert_eq!(hooks["Stop"][0], user["Stop"][0]);
    for event in EVENTS {
        let ours = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": format!("'{WINDOWS_LAUNCHER}' agent mcode-hook {event}"),
            "commandWindows": format!("\"{WINDOWS_LAUNCHER}\" agent mcode-hook {event}"), "timeout": 5 }] });
        assert_eq!(hooks[event].as_array().unwrap().last(), Some(&ours));
    }
    assert_eq!([status(&file, WINDOWS_LAUNCHER), status(&file, "")], ["installed"; 2]);
    assert_eq!(windows(Install, &file), "unchanged");
    // A Linux entry has no `commandWindows`: on Windows it counts as changed, so an install writes the Windows form.
    let linux = file_with(&folder, "linux.json", &json!({ "hooks": {} }));
    assert_eq!((install(&linux), status(&linux, "")), ("installed", "changed"));
    assert_eq!((windows(Install, &linux), status(&linux, WINDOWS_LAUNCHER)), ("installed", "installed"));
    // The same `"enabled": true` rule as on Linux.
    let mut off = read_json(&file);
    off["enabled"] = json!(false);
    fs::write(&file, off.to_string()).unwrap();
    assert_eq!(status(&file, WINDOWS_LAUNCHER), "changed");
    assert_eq!((windows(Install, &file), status(&file, WINDOWS_LAUNCHER)), ("installed", "installed"));
    assert_eq!(windows(Remove, &file), "removed");
    assert_eq!(read_json(&file), json!({ "hooks": user, "enabled": true }));
}

#[test]
fn mcode_a_windows_install_refuses_a_launcher_that_cmd_exe_cannot_run_safely() {
    let folder = tempfile::tempdir().unwrap();
    let file = at(&folder, "hooks.json");
    for launcher in
        ["asb.cmd", r"C:\made-up\asb", r"C:\made %PATH%\asb.cmd", "C:\\made\"up\\asb.cmd", "/opt/made-up/asb"]
    {
        assert_eq!(change(Install, &file, launcher, Windows), "cannot write", "{launcher}");
    }
}

#[cfg(unix)]
#[test]
fn bridge_changes_preserve_foreign_servers_unless_forced() {
    use asb_core::hook_install::mcode::{McpEntry, McpState::*, change_mcode_mcp, mcode_mcp_status};
    let folder = tempfile::tempdir().unwrap();
    let file = at(&folder, "mcp.json");
    let original = r#"{"mcpServers":{"asb-bridge":{"command":"other"},"keep":{}}}"#;
    fs::write(&file, original).unwrap();
    let bundle = "/test/bridge.js";
    for (action, is_forced, result, state) in [
        (Install, false, "foreign", Foreign),
        (Remove, false, "foreign", Foreign),
        (Install, true, "installed", Own { installed: true }),
        (Install, false, "unchanged", Own { installed: true }),
        (Remove, false, "removed", Missing),
        (Remove, false, "not installed", Missing),
    ] {
        let entry = McpEntry { bundle, command: LAUNCHER, is_forced };
        assert_eq!(change_mcode_mcp(action, folder.path().to_str().unwrap(), entry, &|_| Ok(())), result);
        assert_eq!(mcode_mcp_status(&file, bundle, LAUNCHER), state);
        if state == Foreign {
            assert_eq!(fs::read_to_string(&file).unwrap(), original);
        }
        assert_eq!(read_json(&file)["mcpServers"]["keep"], json!({}));
    }
}
