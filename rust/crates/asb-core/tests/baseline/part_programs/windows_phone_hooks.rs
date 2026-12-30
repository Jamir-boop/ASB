//! `test/windows-phone-hooks.test.mjs` at the functions of the installer: the Windows rules, on each system.

use std::fs;

use asb_core::hook_install::{HookAction, PermissionRequestHook, claude, codex, phone_hook_launcher};
use asb_core::js;
use asb_core::platform::{Env, Platform};
use serde_json::json;

use super::{change_with, read_json};
use crate::support::{at, env};

const WINDOWS: Platform = Platform::Windows;

struct Fixture {
    home: tempfile::TempDir,
    env: Env,
    launcher: String,
}

fn fixture() -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let roaming = at(&home, "Sam's roaming");
    let npm = at(&roaming, "npm");
    fs::create_dir_all(&npm).unwrap();
    let launcher = at(&npm, "asb.cmd");
    fs::write(&launcher, "").unwrap();
    let env =
        env(&[("USERPROFILE", &at(&home, "")), ("HOME", &at(&home, "ignored")), ("APPDATA", &roaming), ("PATH", "")]);
    Fixture { home, env, launcher }
}

fn installer_uses_the_npm_launcher(hook: &PermissionRequestHook, file: &str, is_claude: bool) {
    let Fixture { home, env, launcher } = fixture();
    assert_eq!(phone_hook_launcher(&env, WINDOWS).unwrap(), launcher);
    let folder = at(&home, "profile");
    fs::create_dir(&folder).unwrap();
    let target = at(&folder, file);
    let original = json!({ "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "echo own hook" }] }] } });
    let old = js::stringify(&original);
    fs::write(&target, &old).unwrap();
    let status = |launcher: &str| hook.status(std::slice::from_ref(&folder), launcher, WINDOWS)[0].state;
    let install = || change_with(hook, HookAction::Install, &folder, &launcher, WINDOWS);
    assert_eq!(status(&launcher), "not installed");
    assert_eq!(install(), "installed");
    let entry = if is_claude {
        json!({ "matcher": "*", "hooks": [{ "type": "command", "command": format!("& '{}' agent claude-wait", launcher.replace('\'', "''")),
            "timeout": claude::HOOK_TIMEOUT, "shell": "powershell", "onFailure": "continue" }] })
    } else {
        json!({ "matcher": ".*", "hooks": [{ "type": "command", "command": format!("\"{launcher}\" agent codex-wait"), "timeout": codex::HOOK.timeout }] })
    };
    let mut wanted = original.clone();
    wanted["hooks"]["PermissionRequest"] = json!([entry]);
    assert_eq!(js::stringify(&read_json(&target)), js::stringify(&wanted));
    assert_eq!(status(&launcher), "installed");
    assert_eq!(status("D:\\Other\\asb.cmd"), "other launcher");
    assert_eq!(install(), "unchanged");
    if is_claude {
        wanted["hooks"]["PermissionRequest"][0]["hooks"][0]["shell"] = "bash".into();
        fs::write(&target, js::stringify(&wanted)).unwrap();
        assert_eq!(status(&launcher), "other launcher");
        assert_eq!(install(), "installed");
    }
    assert_eq!(change_with(hook, HookAction::Remove, &folder, "", WINDOWS), "removed");
    assert_eq!(read_json(&target), original);
    assert_eq!(fs::read_to_string(format!("{target}.asb-backup")).unwrap(), old);
}

#[test]
fn windows_claude_wait_installer_uses_the_npm_launcher_and_keeps_the_first_backup() {
    installer_uses_the_npm_launcher(&claude::HOOK, "settings.json", true);
}

#[test]
fn windows_codex_wait_installer_uses_the_npm_launcher_and_keeps_the_first_backup() {
    installer_uses_the_npm_launcher(&codex::HOOK, "hooks.json", false);
}

/// The refusal texts of the command are for part 3B.
#[test]
fn windows_hook_install_finds_a_custom_path_prefix_and_no_missing_launcher() {
    let Fixture { home, mut env, launcher } = fixture();
    env.insert("APPDATA".into(), at(&home, "missing"));
    assert_eq!(phone_hook_launcher(&env, WINDOWS).unwrap(), "");
    let npm = asb_core::path::dirname(&launcher).to_owned();
    env.insert("PATH".into(), format!("relative;;{npm}"));
    assert_eq!(phone_hook_launcher(&env, WINDOWS).unwrap(), launcher);
    for configured in ["D:\\%variable%\\asb.cmd", "D:\\x\\asb.EXE", "\\\\host\\x\\asb.bat"] {
        env.insert("ASB_INSTALLED_LAUNCHER".into(), configured.into());
        assert_eq!(phone_hook_launcher(&env, WINDOWS).unwrap(), configured);
    }
    for unusable in ["asb.cmd", "D:\\x\\asb", "D:\\x\\asb.ps1", "D:\\x\\asb.cmd "] {
        env.insert("ASB_INSTALLED_LAUNCHER".into(), unusable.into());
        assert_eq!(phone_hook_launcher(&env, WINDOWS).unwrap(), launcher);
    }
}

/// It runs only on Windows, in the shells in which the two apps run their hooks.
#[cfg(windows)]
#[test]
fn the_installed_command_passes_stdin_and_args_through_real_windows_shells() {
    use std::io::Write as _;
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};

    let Fixture { home, launcher, .. } = fixture();
    fs::write(&launcher, "@echo off\r\necho %*\r\n%SystemRoot%\\System32\\findstr.exe \"^\"\r\n").unwrap();
    let system = format!("{}\\System32", std::env::var("SystemRoot").unwrap());
    let input = r#"{"hook_event_name":"PermissionRequest"}"#;
    for (hook, file, wait) in
        [(&claude::HOOK, "settings.json", "claude-wait"), (&codex::HOOK, "hooks.json", "codex-wait")]
    {
        let folder = at(&home, wait);
        fs::create_dir(&folder).unwrap();
        assert_eq!(change_with(hook, HookAction::Install, &folder, &launcher, WINDOWS), "installed");
        let entry = read_json(at(&folder, file))["hooks"]["PermissionRequest"][0]["hooks"][0].clone();
        let line = entry["command"].as_str().unwrap();
        let mut command = if entry["shell"] == "powershell" {
            let mut command = Command::new(format!("{system}\\WindowsPowerShell\\v1.0\\powershell.exe"));
            command.args(["-NoProfile", "-NonInteractive", "-Command", line]);
            command
        } else {
            let mut command = Command::new(format!("{system}\\cmd.exe"));
            command.raw_arg(format!("/d /C \"{line}\""));
            command
        };
        command.current_dir(home.path()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        child.stdin.take().unwrap().write_all(format!("{input}\r\n").as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace('\r', "");
        assert_eq!((text(&output.stdout), text(&output.stderr)), (format!("agent {wait}\n{input}\n"), String::new()));
    }
}
