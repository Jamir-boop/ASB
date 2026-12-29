//! The installers of the agy and MiniMax Code hooks against `fixtures/agent-hook-files.json`, which `fixtures/make-agent-hook-files.mjs` made with Node.js and the baseline.

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::Path;

use asb_core::hook_install::HookAction;
use asb_core::hook_install::agy::{
    agy_hook_doctor, agy_hook_status, agy_title_status, change_agy_hook, change_agy_title,
};
use asb_core::hook_install::mcode::{
    McpEntry, McpState, change_mcode_hook, change_mcode_mcp, mcode_hook_status, mcode_mcp_status,
};
use asb_core::platform::Platform;
use asb_core::safe_file::{create_private_dir, set_mode};
use serde_json::{Value, json};

use super::file_mode;
use crate::support::env;

const BUNDLE: &str = "/data/made-up/mcode.js";

/// The long runs of the letter x as `<X:count>`.
fn compress(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(&"x".repeat(50)) {
        let count = rest[at..].bytes().take_while(|byte| *byte == b'x').count();
        result += &format!("{}<X:{count}>", &rest[..at]);
        rest = &rest[at + count..];
    }
    result + rest
}

fn expand(text: &str) -> String {
    let Some((start, rest)) = text.split_once("<X:") else { return text.to_owned() };
    let (count, end) = rest.split_once('>').unwrap();
    format!("{start}{}{end}", "x".repeat(count.parse().unwrap()))
}

fn play(case: &Value, dir: &str) -> Value {
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let (kind, form) = (text(&case["kind"]), text(&case["file"]));
    let platform = if case["platform"] == "win32" { Platform::Windows } else { Platform::Linux };
    let folder = format!("{dir}/agent/config");
    create_private_dir(if form == "no folder" { dir } else { &folder }).unwrap();
    let file = format!("{folder}/{}", if kind == "mcp" { "mcp.json" } else { "hooks.json" });
    let real = if form == "link" { format!("{dir}/real.json") } else { file.clone() };
    match form.as_str() {
        "folder" => fs::create_dir(&file).unwrap(),
        "link" => symlink(&real, &file).unwrap(),
        "dangling" => symlink(format!("{dir}/missing.json"), &file).unwrap(),
        _ => {}
    }
    if form == "good" || form == "link" {
        fs::write(&real, expand(case["text"].as_str().unwrap())).unwrap();
        set_mode(&real, case["mode"].as_u64().unwrap() as u32).unwrap();
    }
    let results: Vec<_> = case["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| {
            let launcher = &text(&step["launcher"]);
            let command = step["command"].as_str().unwrap_or_default();
            let before_rename = |_: &Path| -> io::Result<()> {
                if step["change"] == true { fs::write(&real, r#"{"changed":"meanwhile"}"#) } else { Ok(()) }
            };
            if step["action"] == "status" {
                return match kind.as_str() {
                    "agy" => agy_hook_status(&file, launcher, platform).to_owned(),
                    "title" => agy_title_status(&file, launcher, platform).to_owned(),
                    "mcode" => mcode_hook_status(&file, launcher, platform).to_owned(),
                    _ => match mcode_mcp_status(&file, BUNDLE, command) {
                        McpState::Missing => json!({ "installed": false }),
                        McpState::Invalid => json!({ "installed": false, "invalid": true }),
                        McpState::Own { installed } => json!({ "installed": installed, "foreign": false }),
                        McpState::Foreign => json!({ "installed": false, "foreign": true }),
                    }
                    .to_string(),
                };
            }
            let action = if step["action"] == "install" { HookAction::Install } else { HookAction::Remove };
            let change = match kind.as_str() {
                "agy" => change_agy_hook,
                "title" => change_agy_title,
                "mcode" => change_mcode_hook,
                _ => {
                    let entry = McpEntry { bundle: BUNDLE, command, is_forced: step["force"] == true };
                    return change_mcode_mcp(action, &folder, entry, &before_rename).to_owned();
                }
            };
            change(action, &file, launcher, platform, &before_rename).to_owned()
        })
        .collect();
    let read = |path: &str| {
        fs::metadata(path).ok().filter(fs::Metadata::is_file)?;
        Some(format!("{:o} {}", file_mode(path), compress(&fs::read_to_string(path).unwrap())))
    };
    let is_link = fs::symlink_metadata(&file).is_ok_and(|info| info.is_symlink());
    json!({ "results": results, "after": { "file": read(&file), "backup": read(&format!("{real}.asb-backup")), "isLink": is_link } })
}

#[test]
fn the_agy_and_mcode_installers_do_what_1_26_0_does() {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agent-hook-files.json");
    let file = std::env::var("ASB_AGENT_HOOK_FILES").unwrap_or_else(|_| default.into());
    let values: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    let (cases, doctors) = (values["cases"].as_array().unwrap(), values["doctors"].as_array().unwrap());
    assert!(cases.len() >= 60 && doctors.len() >= 15);
    let work = tempfile::tempdir().unwrap();
    let mut differ = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let got = play(case, work.path().join(index.to_string()).to_str().unwrap());
        if got["results"] != case["results"] || got["after"] != case["after"] {
            differ.push(format!("{case}\n  got {got}"));
        }
    }
    for (index, case) in doctors.iter().enumerate() {
        let got = doctor(case, &work.path().join(format!("doctor-{index}")));
        if got != json!([case["rows"], case["advice"]]) {
            differ.push(format!("{case}\n  got {got}"));
        }
    }
    let count = cases.len() + doctors.len();
    assert!(differ.is_empty(), "{} of {count} differ\n{}", differ.len(), differ[..differ.len().min(6)].join("\n"));
}

/// The lines of `asb doctor`. The caller puts them into the group `Options`.
fn doctor(case: &Value, home: &Path) -> Value {
    fs::create_dir(home).unwrap();
    for (name, text) in case["files"].as_object().unwrap() {
        let file = home.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text.as_str().unwrap()).unwrap();
        set_mode(&file, 0o755).unwrap();
    }
    let (home, bin) = (home.to_str().unwrap(), home.join("bin"));
    let launcher = case["launcher"].as_str().unwrap();
    let env = env(&[("HOME", home), ("PATH", bin.to_str().unwrap()), ("ASB_INSTALLED_LAUNCHER", launcher)]);
    let (rows, advice) = agy_hook_doctor(&env, Platform::Linux).unwrap();
    let rows: Vec<_> = rows.iter().map(|row| json!([row.id, "Options", row.level, row.text])).collect();
    json!([rows, advice])
}
