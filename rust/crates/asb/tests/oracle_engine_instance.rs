//! Oracle test comparing `asb::{instance, service, icon, usage}` against 300 random cases recorded
//! from real 1.26.0 scripts under Node.js 24 (`fixtures/engine-instance.json`).

#![cfg(unix)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::{Arc, Mutex};

use asb::icon::{ASB_APP_ID, IconOptions, exec_argument, register_app_icon};
use asb::instance::{
    RuntimeHooks, ServiceRuntime, prepare_instance_runtime, publish_instance_runtime, read_quit_marker_with,
    read_service_runtime_with, remove_instance_runtime,
};
use asb::service::{
    AUTOSTART_MARKER, NodeChoice, SESSION_UNIT_MARKER, ServiceOptions, UNIT_MARKER, autostart_path,
    main as service_main, session_unit_path, unit_path,
};
use asb::usage::{UsageOptions, format_stamp, main as usage_main};
use asb_core::js;
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOptions, RunOutput};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::LocalSet;

const TOKEN_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TOKEN_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SOURCE_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"10\"/></svg>\n";

fn run_local<F: std::future::Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = LocalSet::new();
    local.block_on(&runtime, future)
}

fn chmod(path: impl AsRef<Path>, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn norm(text: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = text.to_owned();
    for (token, actual) in pairs {
        if !actual.is_empty() {
            out = out.replace(actual, token);
        }
    }
    // Replace random `.json.<12hex>.tmp` suffix from atomic temp file names.
    let bytes = out.as_bytes();
    let needle = b".json.";
    let mut result = String::with_capacity(out.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(needle)
            && i + needle.len() + 16 <= bytes.len()
            && bytes[i + needle.len()..i + needle.len() + 12].iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && &bytes[i + needle.len() + 12..i + needle.len() + 16] == b".tmp"
        {
            result.push_str(".json.{TMP}.tmp");
            i += needle.len() + 16;
        } else {
            let ch = out[i..].chars().next().unwrap();
            result.push(ch);
            i += ch.len_utf8();
        }
    }
    result
}

fn fill_stamps(text: &str) -> String {
    let mut out = text.to_owned();
    for ms in [4_000_000_000_000i64, 1_760_000_000_000, 1_760_001_000_000] {
        let placeholder = format!("{{STAMP:{ms}}}");
        if out.contains(&placeholder) {
            out = out.replace(&placeholder, &format_stamp(ms as f64));
        }
    }
    out
}

fn str_field<'a>(case: &'a Value, key: &str) -> &'a str {
    case[key].as_str().unwrap_or("")
}

fn bool_field(case: &Value, key: &str) -> bool {
    case[key].as_bool().unwrap_or(false)
}

async fn check_instance_case(index: usize, case: &Value) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_str().unwrap();
    let kind = str_field(case, "kind");
    let xdg_mode = str_field(case, "xdgMode");
    let foreign_uid = bool_field(case, "foreignUid");
    let dir_mode = case["dirMode"].as_u64().unwrap() as u32;
    let file_mode = case["fileMode"].as_u64().unwrap() as u32;
    let file_state = str_field(case, "fileState");
    let pid_state = str_field(case, "pidState");
    let answers = bool_field(case, "answers");
    let mutated = bool_field(case, "mutatedBeforePublish");
    let remove_matches = bool_field(case, "removeMatches");
    let root_exists = bool_field(case, "rootExists");

    let rt_root = temp.path().join("rt");
    let state_root = temp.path().join("state");
    let mut env = Env::new();
    env.insert("HOME".into(), home.to_owned());
    env.insert("XDG_STATE_HOME".into(), state_root.to_str().unwrap().to_owned());
    if xdg_mode == "abs" {
        env.insert("XDG_RUNTIME_DIR".into(), rt_root.to_str().unwrap().to_owned());
    } else if xdg_mode == "relative" {
        env.insert("XDG_RUNTIME_DIR".into(), "rel/rt".into());
    }

    let target_dir = if xdg_mode == "abs" { rt_root.join("asb") } else { state_root.join("asb").join("run") };
    let target_root = target_dir.parent().unwrap();
    let file_name = if kind == "read_quit_marker" { "stopped.json" } else { "service.json" };
    let file_path = target_dir.join(file_name);

    if root_exists {
        fs::create_dir_all(target_root).unwrap();
        if file_state != "missing" || dir_mode != 0o700 {
            fs::create_dir_all(&target_dir).unwrap();
        }
    }
    if root_exists && file_state != "missing" {
        if file_state == "symlink" {
            let real = temp.path().join("linked.json");
            fs::write(&real, format!("{{\"schema\":1,\"pid\":101,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}\n"))
                .unwrap();
            chmod(&real, 0o600);
            symlink(&real, &file_path).unwrap();
        } else if file_state == "dir" {
            fs::create_dir_all(&file_path).unwrap();
        } else {
            let valid = if kind == "read_quit_marker" {
                format!("{{\"schema\":1,\"token\":\"{TOKEN_A}\"}}\n")
            } else {
                format!("{{\"schema\":1,\"pid\":101,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}\n")
            };
            let payload = match file_state {
                "valid" => valid,
                "valid_111_marker" => format!("{{\"schema\":1,\"pid\":55,\"token\":\"{TOKEN_A}\"}}\n"),
                "malformed" => "{broken".to_owned(),
                "bad_schema" => {
                    if kind == "read_quit_marker" {
                        format!("{{\"schema\":2,\"token\":\"{TOKEN_A}\"}}\n")
                    } else {
                        format!("{{\"schema\":2,\"pid\":101,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}\n")
                    }
                }
                "bad_pid" => format!("{{\"schema\":1,\"pid\":0,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\"}}\n"),
                "bad_port" => format!("{{\"schema\":1,\"pid\":101,\"port\":70000,\"sourceToken\":\"{TOKEN_A}\"}}\n"),
                "bad_token" => {
                    if kind == "read_quit_marker" {
                        format!("{{\"schema\":1,\"token\":\"{}\"}}\n", "Z".repeat(64))
                    } else {
                        format!("{{\"schema\":1,\"pid\":101,\"port\":4629,\"sourceToken\":\"{}\"}}\n", "A".repeat(64))
                    }
                }
                "extra_key" => {
                    if kind == "read_quit_marker" {
                        format!("{{\"schema\":1,\"token\":\"{TOKEN_A}\",\"extra\":1}}\n")
                    } else {
                        format!(
                            "{{\"schema\":1,\"pid\":101,\"port\":4629,\"sourceToken\":\"{TOKEN_A}\",\"extra\":1}}\n"
                        )
                    }
                }
                "oversized" => format!("{}{valid}", " ".repeat(4097 - valid.len())),
                "exact_4096" => format!("{}{valid}", " ".repeat(4096 - valid.len())),
                other => panic!("unexpected fileState {other}"),
            };
            fs::write(&file_path, payload).unwrap();
            chmod(&file_path, file_mode);
        }
        chmod(&target_dir, dir_mode);
    }

    let own_uid = foreign_uid.then(|| rustix::process::getuid().as_raw().wrapping_add(1));
    let pid_fn = |_: u32| -> Option<String> {
        match pid_state {
            "dead" => Some("ESRCH".to_owned()),
            "eperm" => Some("EPERM".to_owned()),
            _ => None,
        }
    };
    let hooks = RuntimeHooks { own_uid, pid_error: Some(&pid_fn) };

    let mut ok = true;
    let mut result = Value::Null;
    let mut error = Value::Null;
    match kind {
        "read_runtime" => {
            if let Some(rt) = read_service_runtime_with(&env, Platform::Linux, home, own_uid) {
                result =
                    serde_json::json!({ "schema": 1, "pid": rt.pid, "port": rt.port, "sourceToken": rt.source_token });
            }
        }
        "read_quit_marker" => {
            if let Some(m) = read_quit_marker_with(&env, Platform::Linux, home, own_uid) {
                result = serde_json::json!({ "schema": m.schema, "token": m.token });
            }
        }
        "prepare_and_publish" => {
            match prepare_instance_runtime(&env, Platform::Linux, home, Some(|_| async move { answers }), &hooks).await
            {
                Ok(prepared) => {
                    if mutated {
                        fs::write(
                            &prepared.file,
                            format!("{{\"schema\":1,\"pid\":999,\"port\":5000,\"sourceToken\":\"{TOKEN_B}\"}}\n"),
                        )
                        .unwrap();
                        chmod(&prepared.file, 0o600);
                    }
                    let new_rt = ServiceRuntime { pid: 202, port: 4635, source_token: TOKEN_B.to_owned() };
                    match publish_instance_runtime(&prepared, &new_rt, own_uid) {
                        Ok(()) => result = Value::String("published".into()),
                        Err(e) => {
                            ok = false;
                            error = Value::String(norm(&e.to_string(), &[("{HOME}", home)]));
                        }
                    }
                }
                Err(e) => {
                    ok = false;
                    error = Value::String(norm(&e.to_string(), &[("{HOME}", home)]));
                }
            }
        }
        "remove_runtime" => {
            let token = if remove_matches { TOKEN_A } else { TOKEN_B };
            match remove_instance_runtime(file_path.to_str().unwrap(), 101, token, Platform::Linux, own_uid) {
                Ok(()) => result = Value::String("done".into()),
                Err(e) => {
                    ok = false;
                    error = Value::String(norm(&e.to_string(), &[("{HOME}", home)]));
                }
            }
        }
        other => panic!("unknown instance kind {other}"),
    }

    let (after_exists, after_text) = match fs::symlink_metadata(&file_path) {
        Ok(info) => (true, if info.is_file() { Some(fs::read_to_string(&file_path).unwrap()) } else { None }),
        Err(_) => (false, None),
    };
    let expected = &case["expected"];
    assert_eq!(ok, expected["ok"].as_bool().unwrap(), "case {index} instance ok mismatch: {case}");
    assert_eq!(result, expected["result"], "case {index} instance result mismatch: {case}");
    assert_eq!(error, expected["error"], "case {index} instance error mismatch: {case}");
    assert_eq!(after_exists, expected["afterExists"].as_bool().unwrap(), "case {index} afterExists mismatch");
    assert_eq!(after_text.as_deref(), expected["afterText"].as_str(), "case {index} afterText mismatch");
}

async fn check_service_case(
    index: usize,
    case: &Value,
    shared_node: &str,
    shared_launcher: &str,
    fake_default_launcher: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_str().unwrap();
    let cmd = str_field(case, "cmd");
    let manager = bool_field(case, "manager");
    let target = str_field(case, "target");
    let is_active_service = str_field(case, "isActiveService");
    let disable_fails = bool_field(case, "disableFails");
    let fail_on = str_field(case, "failOn");
    let desktop = str_field(case, "desktop");
    let desktop_session = str_field(case, "desktopSession");
    let config_mode = str_field(case, "configMode");
    let launcher_mode = str_field(case, "launcherMode");
    let unit_state = str_field(case, "unitState");
    let session_state = str_field(case, "sessionState");
    let entry_state = str_field(case, "entryState");
    let has_running = bool_field(case, "hasRunning");
    let board_open = bool_field(case, "boardOpen");
    let status_bad = bool_field(case, "statusBad");
    let main_pid = str_field(case, "mainPid");
    let mgr_display = str_field(case, "mgrDisplay");
    let mgr_wayland = str_field(case, "mgrWayland");
    let mgr_dbus = str_field(case, "mgrDbus");
    let mgr_tray_off = bool_field(case, "mgrTrayOff");
    let eng_display = str_field(case, "engDisplay");
    let tray_state = str_field(case, "trayState");

    let config_dir = temp.path().join("config");
    let runtime_dir = temp.path().join("runtime");
    let mut env = Env::new();
    env.insert("HOME".into(), home.to_owned());
    env.insert(
        "XDG_CONFIG_HOME".into(),
        if config_mode == "abs" { config_dir.to_str().unwrap().to_owned() } else { "relative/cfg".into() },
    );
    env.insert("XDG_RUNTIME_DIR".into(), runtime_dir.to_str().unwrap().to_owned());
    if !desktop.is_empty() {
        env.insert("XDG_CURRENT_DESKTOP".into(), desktop.to_owned());
    }
    if !desktop_session.is_empty() {
        env.insert("DESKTOP_SESSION".into(), desktop_session.to_owned());
    }
    match launcher_mode {
        "installed" => {
            env.insert("ASB_INSTALLED_LAUNCHER".into(), shared_launcher.to_owned());
        }
        "bad_space" => {
            env.insert("ASB_INSTALLED_LAUNCHER".into(), "/bad path/asb".into());
        }
        "missing" => {
            env.insert("ASB_INSTALLED_LAUNCHER".into(), temp.path().join("nope-asb").to_str().unwrap().to_owned());
        }
        _ => {}
    }

    let unit_file = unit_path(&env, home);
    let session_file = session_unit_path(&env, home);
    let entry_file = autostart_path(&env, home);

    if config_mode == "abs" {
        let setup = |file: &str, state: &str, marker: &str| {
            if state == "missing" {
                return;
            }
            fs::create_dir_all(Path::new(file).parent().unwrap()).unwrap();
            match state {
                "asb" => fs::write(file, format!("{marker}\n[Old]\n")).unwrap(),
                "foreign" => fs::write(file, "[Foreign]\nExec=/bin/true\n").unwrap(),
                "symlink" => {
                    let target_file = temp
                        .path()
                        .join(format!("link-target-{}", Path::new(file).file_name().unwrap().to_str().unwrap()));
                    fs::write(&target_file, format!("{marker}\nKeep\n")).unwrap();
                    symlink(&target_file, file).unwrap();
                }
                _ => {}
            }
        };
        setup(&unit_file, unit_state, UNIT_MARKER);
        setup(&session_file, session_state, SESSION_UNIT_MARKER);
        setup(&entry_file, entry_state, AUTOSTART_MARKER);
    }

    let calls = Mutex::new(Vec::<Vec<String>>::new());
    let runner = |program: &str, args: &[&str], _: &RunOptions| -> Result<RunOutput, RunError> {
        let mut row = vec![program.to_owned()];
        row.extend(args.iter().map(|s| (*s).to_owned()));
        calls.lock().unwrap().push(row);
        if fail_on != "none" && args.get(1) == Some(&fail_on) {
            return Err(RunError {
                message: "Synthetic failure\nline 2".into(),
                exit_code: Some(1),
                ..RunError::default()
            });
        }
        if args.get(1) == Some(&"show-environment") {
            if cmd == "session-start" {
                let mut lines = Vec::new();
                if !mgr_display.is_empty() {
                    lines.push(format!("DISPLAY={mgr_display}"));
                }
                if !mgr_wayland.is_empty() {
                    lines.push(format!("WAYLAND_DISPLAY={mgr_wayland}"));
                }
                if !mgr_dbus.is_empty() {
                    lines.push(format!("DBUS_SESSION_BUS_ADDRESS={mgr_dbus}"));
                }
                if mgr_tray_off {
                    lines.push("ASB_TRAY=0".to_owned());
                }
                let stdout = if lines.is_empty() { String::new() } else { format!("{}\n", lines.join("\n")) };
                return Ok(RunOutput { stdout, stderr: String::new() });
            }
            if !manager {
                return Err(RunError { message: "No user manager".into(), exit_code: Some(1), ..RunError::default() });
            }
            return Ok(RunOutput::default());
        }
        if args.get(1) == Some(&"show") && args.get(2) == Some(&"-p") {
            return Ok(RunOutput { stdout: main_pid.to_owned(), stderr: String::new() });
        }
        if args.get(1) == Some(&"is-active") && args.get(2) == Some(&"graphical-session.target") {
            if target != "active" {
                return Err(RunError {
                    message: "inactive".into(),
                    exit_code: Some(3),
                    stdout: format!("{target}\n"),
                    ..RunError::default()
                });
            }
            return Ok(RunOutput { stdout: "active\n".into(), stderr: String::new() });
        }
        if args.get(1) == Some(&"is-active") && args.get(2) == Some(&"asb.service") {
            if is_active_service == "active" {
                return Ok(RunOutput { stdout: "active\n".into(), stderr: String::new() });
            }
            if is_active_service == "empty_err" {
                return Err(RunError { message: "err".into(), exit_code: Some(1), ..RunError::default() });
            }
            return Err(RunError {
                message: "inactive".into(),
                exit_code: Some(3),
                stdout: format!("{is_active_service}\n"),
                ..RunError::default()
            });
        }
        if args.get(1) == Some(&"disable") && disable_fails {
            return Err(RunError { message: "No user manager".into(), exit_code: Some(1), ..RunError::default() });
        }
        Ok(RunOutput::default())
    };

    let rep = [
        ("{HOME}", home),
        ("{INSTALLED}", shared_launcher),
        ("{LAUNCHER}", fake_default_launcher),
        ("{NODE}", shared_node),
    ];
    let out = RefCell::new(Vec::<String>::new());
    let err_lines = RefCell::new(Vec::<String>::new());
    let log = |line: &str| out.borrow_mut().push(norm(line, &rep));
    let log_error = |line: &str| err_lines.borrow_mut().push(norm(line, &rep));

    let running =
        RefCell::new(has_running.then(|| ServiceRuntime { pid: 10, port: 1111, source_token: TOKEN_A.to_owned() }));
    let find_fn = |_: &Env| {
        let current = running.borrow().clone();
        Box::pin(async move { current }) as asb::service::BoxFuture<'_, Option<ServiceRuntime>>
    };
    let request_fn = |_: &ServiceRuntime, _: &str| {
        let reply = if status_bad {
            asb::instance::InstanceReply { status_code: 500, body: js::parse_lossless("{}").unwrap() }
        } else {
            let body = if board_open { r#"{"ui":{"clients":[{"clientId":"b"}]}}"# } else { r#"{"ui":{"clients":[]}}"# };
            asb::instance::InstanceReply { status_code: 200, body: js::parse_lossless(body).unwrap() }
        };
        Box::pin(async move { Ok(reply) }) as asb::service::BoxFuture<'_, io::Result<asb::instance::InstanceReply>>
    };
    let stop_fn = |rt: Option<ServiceRuntime>, log_line: &dyn Fn(&str), follow: bool| {
        calls.lock().unwrap().push(vec![
            "fake".into(),
            "stop".into(),
            if follow { "follow" } else { "quit" }.into(),
            if rt.is_some() { "some" } else { "none" }.into(),
        ]);
        log_line(if rt.is_some() { "ASB engine stopped." } else { "ASB engine is not running." });
        *running.borrow_mut() = None;
        Box::pin(async { Ok(0) }) as asb::service::BoxFuture<'_, io::Result<i32>>
    };
    let start_fn = |_: &Env, _: &str, _: asb_core::process::Runner<'_>| {
        calls.lock().unwrap().push(vec!["fake".into(), "start".into()]);
        let next = ServiceRuntime { pid: 20, port: 2222, source_token: TOKEN_B.to_owned() };
        *running.borrow_mut() = Some(next.clone());
        Box::pin(async move { Ok(next) }) as asb::service::BoxFuture<'_, io::Result<ServiceRuntime>>
    };
    let read_file = |p: &str| -> io::Result<String> {
        match p {
            "/proc/42/environ" => {
                if eng_display == "missing_file" {
                    Err(io::Error::from(io::ErrorKind::NotFound))
                } else if eng_display.is_empty() {
                    Ok(String::new())
                } else {
                    Ok(format!("DISPLAY={eng_display}\0"))
                }
            }
            "/proc/42/task/42/children" => Ok(match tray_state {
                "none" => "44 ",
                "py" => "45 ",
                _ => "45 46 ",
            }
            .to_owned()),
            "/proc/44/cmdline" => Ok("node\0other.mjs\0".to_owned()),
            "/proc/45/cmdline" => Ok("python3\0/opt/asb/scripts/asb-tray.py\0".to_owned()),
            _ => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    };
    let read_dir = |_: &str| Ok(vec!["42".to_owned()]);

    let mut opts = ServiceOptions::new(&env, home, Platform::Linux);
    opts.run_cmd = &runner;
    opts.log = &log;
    opts.log_error = &log_error;
    opts.default_launcher = Some(fake_default_launcher);
    opts.node = NodeChoice::Explicit(shared_node);
    opts.find = Some(&find_fn);
    opts.request = Some(&request_fn);
    opts.stop = &stop_fn;
    opts.start = &start_fn;
    opts.read_file = Some(&read_file);
    opts.read_dir = Some(&read_dir);

    let args = if cmd == "bad" { vec!["bogus"] } else { vec![cmd] };
    let (ok, code, error) = match service_main(&args, &opts).await {
        Ok(c) => (true, Value::from(c), Value::Null),
        Err(e) => (false, Value::Null, Value::String(norm(&e.to_string(), &rep))),
    };

    let read_opt = |file: &str| -> Option<String> {
        if config_mode != "abs" {
            return None;
        }
        let info = fs::symlink_metadata(file).ok()?;
        if info.is_symlink() {
            return Some("SYMLINK".to_owned());
        }
        if info.is_file() {
            return Some(norm(&fs::read_to_string(file).unwrap(), &rep));
        }
        Some("NONFILE".to_owned())
    };

    let expected = &case["expected"];
    assert_eq!(ok, expected["ok"].as_bool().unwrap(), "case {index} service ok mismatch: {case}");
    assert_eq!(code, expected["code"], "case {index} service code mismatch: {case}");
    assert_eq!(error, expected["error"], "case {index} service error mismatch: {case}");
    assert_eq!(serde_json::json!(*out.borrow()), expected["out"], "case {index} service out mismatch");
    assert_eq!(serde_json::json!(*err_lines.borrow()), expected["err"], "case {index} service err mismatch");
    assert_eq!(serde_json::json!(*calls.lock().unwrap()), expected["calls"], "case {index} service calls mismatch");
    assert_eq!(read_opt(&unit_file).as_deref(), expected["unitAfter"].as_str(), "case {index} unitAfter mismatch");
    assert_eq!(
        read_opt(&session_file).as_deref(),
        expected["sessionAfter"].as_str(),
        "case {index} sessionAfter mismatch"
    );
    assert_eq!(read_opt(&entry_file).as_deref(), expected["entryAfter"].as_str(), "case {index} entryAfter mismatch");
}

fn check_icon_case(index: usize, case: &Value, shared_node: &str, shared_launcher: &str) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_str().unwrap();
    let project_name = str_field(case, "projectName");
    let data_name = str_field(case, "dataName");
    let missing_source_icon = bool_field(case, "missingSourceIcon");
    let launcher_mode = str_field(case, "launcherMode");
    let check_only = bool_field(case, "checkOnly");
    let existing_desktop = str_field(case, "existingDesktop");
    let existing_icon = str_field(case, "existingIcon");

    let project_root = temp.path().join(project_name);
    let data_dir = temp.path().join(data_name);
    fs::create_dir_all(project_root.join("assets").join("icons")).unwrap();
    if !missing_source_icon {
        fs::write(project_root.join("assets").join("icons").join(format!("{ASB_APP_ID}.svg")), SOURCE_SVG).unwrap();
    }
    fs::create_dir_all(project_root.join("scripts")).unwrap();
    fs::write(project_root.join("scripts/asb"), "").unwrap();
    chmod(project_root.join("scripts/asb"), 0o755);

    let icon_path = data_dir.join("icons/hicolor/scalable/apps").join(format!("{ASB_APP_ID}.svg"));
    let desktop_path = data_dir.join("applications").join(format!("{ASB_APP_ID}.desktop"));
    if existing_desktop != "missing" {
        fs::create_dir_all(desktop_path.parent().unwrap()).unwrap();
        match existing_desktop {
            "foreign" => fs::write(&desktop_path, "[Desktop Entry]\nName=Other\n").unwrap(),
            "owned_source_mjs" => fs::write(
                &desktop_path,
                format!("[Desktop Entry]\n# Generated by ASB: {ASB_APP_ID}\nExec=\"{shared_node}\" \"/x/scripts/asb-desktop.mjs\"\n"),
            )
            .unwrap(),
            "owned_source_asb" => {
                fs::write(&desktop_path, format!("[Desktop Entry]\n# Generated by ASB: {ASB_APP_ID}\nExec=\"/x/scripts/asb\"\n"))
                    .unwrap()
            }
            "owned_other" => {
                fs::write(&desktop_path, format!("[Desktop Entry]\n# Generated by ASB: {ASB_APP_ID}\nExec=\"/opt/other/asb\"\n"))
                    .unwrap()
            }
            "symlink" => {
                let target = temp.path().join("user.desktop");
                fs::write(&target, format!("# Generated by ASB: {ASB_APP_ID}\nKeep\n")).unwrap();
                symlink(&target, &desktop_path).unwrap();
            }
            "dir" => fs::create_dir_all(&desktop_path).unwrap(),
            _ => {}
        }
    }
    if existing_icon != "missing" {
        fs::create_dir_all(icon_path.parent().unwrap()).unwrap();
        match existing_icon {
            "same" => fs::write(&icon_path, SOURCE_SVG).unwrap(),
            "foreign" => fs::write(&icon_path, "<svg>user</svg>\n").unwrap(),
            "symlink" => {
                let target = temp.path().join("user.svg");
                fs::write(&target, "<svg>user</svg>\n").unwrap();
                symlink(&target, &icon_path).unwrap();
            }
            "dir" => fs::create_dir_all(&icon_path).unwrap(),
            _ => {}
        }
    }

    let bad_ctrl_root = format!("{}\nExec=bad", project_root.display());
    let env = Env::new();
    let opts = IconOptions {
        project_root: Some(if launcher_mode == "bad_ctrl" { &bad_ctrl_root } else { project_root.to_str().unwrap() }),
        data_dir: Some(if launcher_mode == "bad_rel" { "relative/data" } else { data_dir.to_str().unwrap() }),
        launcher_executable: match launcher_mode {
            "installed" => Some(shared_launcher),
            "bad_eq" => Some("/opt/asb=bad"),
            _ => None,
        },
        check_only,
        ..IconOptions::new(&env, home)
    };

    let rep = [("{HOME}", home), ("{NODE}", shared_node), ("{LAUNCHER}", shared_launcher)];
    let (ok, status, message, error) = match register_app_icon(&opts) {
        Ok(res) => (
            true,
            Value::String(res.status.as_str().to_owned()),
            res.message.map_or(Value::Null, |m| Value::String(norm(&m, &rep))),
            Value::Null,
        ),
        Err(e) => (false, Value::Null, Value::Null, Value::String(norm(&e.to_string(), &rep))),
    };

    let read_opt = |file: &Path| -> Option<String> {
        let info = fs::symlink_metadata(file).ok()?;
        if info.is_symlink() {
            return Some("SYMLINK".to_owned());
        }
        if info.is_dir() {
            return Some("DIR".to_owned());
        }
        Some(norm(&fs::read_to_string(file).unwrap(), &rep))
    };

    let expected = &case["expected"];
    assert_eq!(ok, expected["ok"].as_bool().unwrap(), "case {index} icon ok mismatch: {case}");
    assert_eq!(status, expected["status"], "case {index} icon status mismatch: {case}");
    assert_eq!(message, expected["message"], "case {index} icon message mismatch: {case}");
    assert_eq!(error, expected["error"], "case {index} icon error mismatch: {case}");
    assert_eq!(read_opt(&icon_path).as_deref(), expected["iconAfter"].as_str(), "case {index} iconAfter mismatch");
    // The entry of a source run names `asb` and no Node.js.
    let own = |name: &str| exec_argument(&norm(project_root.join(name).to_str().unwrap(), &rep));
    let old_command = format!("\"{{NODE}}\" {}", own("scripts/asb-desktop.mjs"));
    let desktop_after = expected["desktopAfter"].as_str().map(|text| text.replace(&old_command, &own("scripts/asb")));
    assert_eq!(read_opt(&desktop_path), desktop_after, "case {index} desktopAfter mismatch");
}

async fn check_usage_case(index: usize, case: &Value) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_str().unwrap();
    let scenario = str_field(case, "scenario");
    let rt_dir = temp.path().join("rt").join("asb");
    fs::create_dir_all(&rt_dir).unwrap();
    chmod(&rt_dir, 0o700);

    let mut env = Env::new();
    env.insert("HOME".into(), home.to_owned());
    env.insert("XDG_RUNTIME_DIR".into(), temp.path().join("rt").to_str().unwrap().to_owned());

    let usage_file = temp.path().join("usage.json");
    match scenario {
        "export_exists" => fs::write(&usage_file, "existing").unwrap(),
        "export_enotdir" => fs::write(&usage_file, "file").unwrap(),
        "import_ok" => fs::write(&usage_file, r#"{"schema":1,"machines":[]}"#).unwrap(),
        "import_bad_json" => fs::write(&usage_file, "{bad").unwrap(),
        "import_http_err" => fs::write(&usage_file, "{}").unwrap(),
        _ => {}
    }

    let replies: Vec<(u16, String)> = case["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row[0].as_u64().unwrap() as u16, row[1].as_str().unwrap().to_owned()))
        .collect();
    let seen = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    if scenario != "export_no_engine" && !replies.is_empty() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let service_file = rt_dir.join("service.json");
        fs::write(
            &service_file,
            format!("{{\"schema\":1,\"pid\":{},\"port\":{port},\"sourceToken\":\"{TOKEN_A}\"}}\n", std::process::id()),
        )
        .unwrap();
        chmod(&service_file, 0o600);
        let seen_clone = seen.clone();
        let mut queue = VecDeque::from(replies);
        tokio::task::spawn_local(async move {
            while let Some((status, body)) = queue.pop_front() {
                let Ok((mut socket, _)) = listener.accept().await else { break };
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut content_len = 0usize;
                let mut header_end = None;
                loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        for line in String::from_utf8_lossy(&raw[..pos]).split("\r\n") {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && raw.len() >= end + content_len
                    {
                        break;
                    }
                }
                let end = header_end.unwrap_or(raw.len());
                let head = String::from_utf8_lossy(&raw[..end]);
                let route =
                    head.split("\r\n").next().unwrap_or("").split_whitespace().take(2).collect::<Vec<_>>().join(" ");
                let req_body = String::from_utf8_lossy(&raw[end..raw.len().min(end + content_len)]).into_owned();
                seen_clone.lock().unwrap().push(vec![route, req_body]);
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });
    }

    let args_owned: Vec<String> =
        case["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().replace("{HOME}", home)).collect();
    let args_refs: Vec<&str> = args_owned.iter().map(String::as_str).collect();
    let out = RefCell::new(Vec::<String>::new());
    let err = RefCell::new(Vec::<String>::new());
    let print = |line: &str| out.borrow_mut().push(norm(line, &[("{HOME}", home)]));
    let print_error = |line: &str| err.borrow_mut().push(norm(line, &[("{HOME}", home)]));
    let mut opts = UsageOptions::new(&env, home, Platform::Linux);
    opts.print = &print;
    opts.print_error = &print_error;
    let code = usage_main(&args_refs, &opts).await;

    let expected = &case["expected"];
    let expected_out: Vec<String> =
        expected["out"].as_array().unwrap().iter().map(|v| fill_stamps(v.as_str().unwrap())).collect();
    let expected_err: Vec<String> =
        expected["err"].as_array().unwrap().iter().map(|v| fill_stamps(v.as_str().unwrap())).collect();
    assert_eq!(code, expected["code"].as_i64().unwrap() as i32, "case {index} usage code mismatch: {case}");
    assert_eq!(*out.borrow(), expected_out, "case {index} usage out mismatch: {case}");
    assert_eq!(*err.borrow(), expected_err, "case {index} usage err mismatch: {case}");
    assert_eq!(serde_json::json!(*seen.lock().unwrap()), expected["seen"], "case {index} usage seen mismatch");
    if scenario == "export_ok" {
        assert_eq!(fs::read_to_string(&usage_file).unwrap(), expected["exportedAfter"].as_str().unwrap());
    }
}

#[test]
fn oracle_engine_instance_300_cases_match_1_26_0() {
    let path = std::env::var("ASB_ENGINE_INSTANCE_FIXTURE")
        .unwrap_or_else(|_| format!("{}/tests/fixtures/engine-instance.json", env!("CARGO_MANIFEST_DIR")));
    let fixture: Value = js::parse(&fs::read_to_string(&path).expect("oracle fixture exists")).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 300, "expected >= 300 cases, got {}", cases.len());

    let shared = tempfile::tempdir().unwrap();
    let shared_node = shared.path().join("fake-node");
    let shared_launcher = shared.path().join("fake-launcher");
    let fake_default = shared.path().join("default-asb");
    for p in [&shared_node, &shared_launcher, &fake_default] {
        fs::write(p, "#!/bin/sh\nexit 0\n").unwrap();
        chmod(p, 0o755);
    }

    run_local(async {
        for (index, case) in cases.iter().enumerate() {
            match str_field(case, "domain") {
                "instance" => check_instance_case(index, case).await,
                "service" => {
                    check_service_case(
                        index,
                        case,
                        shared_node.to_str().unwrap(),
                        shared_launcher.to_str().unwrap(),
                        fake_default.to_str().unwrap(),
                    )
                    .await
                }
                "icon" => {
                    check_icon_case(index, case, shared_node.to_str().unwrap(), shared_launcher.to_str().unwrap())
                }
                "usage" => check_usage_case(index, case).await,
                other => panic!("unknown domain {other}"),
            }
        }
    });
}
