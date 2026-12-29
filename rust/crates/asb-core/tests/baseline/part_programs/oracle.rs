//! The hook installers against `fixtures/engine-programs.json`, which `fixtures/make-engine-programs.mjs` made with Node.js and the baseline.

use std::fs;

use asb_core::hook_install::{HookAction, claude, codex, home_form, phone_hook_launcher};
use asb_core::js;
use asb_core::platform::{Env, Platform};
use asb_core::sources::AppSource;
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::change_with;

#[test]
fn the_installers_give_the_files_and_the_texts_of_the_baseline() {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/engine-programs.json");
    let file = std::env::var("ASB_ENGINE_PROGRAMS").unwrap_or_else(|_| default.into());
    let values = js::parse(&fs::read_to_string(file).unwrap()).unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut index = 0;
    each(&values["files"], 4, |row| {
        index += 1;
        let folder = work.path().join(index.to_string()).to_str().unwrap().to_owned();
        check_file(row, &folder)
    });
    each(&values["commands"], 1, |row| {
        [Platform::Linux, Platform::Windows]
            .map(|platform| json!(claude::HOOK.hook_command(text(&row[0]), platform)))
            .into()
    });
    each(&values["homes"], 2, |row| vec![json!(home_form(text(&row[0]), text(&row[1])))]);
    each(&values["targets"], 1, |row| {
        let sources: Vec<_> = row[0].as_array().unwrap().iter().map(AppSource::from_fields).collect();
        vec![json!(claude::hook_targets(&sources)), json!(codex::hook_targets(&sources))]
    });
    each(&values["launchers"], 1, |row| {
        let variables = row[0].as_object().unwrap().iter();
        let env: Env = variables.map(|(name, value)| (name.clone(), text(value).to_owned())).collect();
        [Platform::Linux, Platform::Windows].map(|platform| json!(phone_hook_launcher(&env, platform).unwrap())).into()
    });
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// Compares the results of each row, which stand after its `inputs` values, and fails with the first rows that differ.
fn each(table: &Value, inputs: usize, mut check: impl FnMut(&[Value]) -> Vec<Value>) {
    let rows = table.as_array().unwrap();
    assert!(rows.len() > 5);
    let results = rows.iter().map(|row| (row, check(row.as_array().unwrap())));
    let differ: Vec<_> = results
        .filter(|(row, got)| row.as_array().unwrap()[inputs..] != got[..])
        .map(|(row, got)| format!("{row}\n  got {}", Value::Array(got)))
        .collect();
    assert!(
        differ.is_empty(),
        "{} of {} differ\n{}",
        differ.len(),
        rows.len(),
        differ[..differ.len().min(10)].join("\n")
    );
}

/// The states of a file, and its change by a removal of the file as it is, by an install, and by a removal after that.
fn check_file(row: &[Value], folder: &str) -> Vec<Value> {
    let (hook, name) = if row[0] == "claude" { (&claude::HOOK, "settings.json") } else { (&codex::HOOK, "hooks.json") };
    let platform = if row[1] == "win32" { Platform::Windows } else { Platform::Linux };
    let launcher = text(&row[2]);
    let bytes = match &row[3] {
        Value::String(text) => text.clone().into_bytes(),
        coded => base64::engine::general_purpose::STANDARD.decode(text(&coded[0])).unwrap(),
    };
    let file = format!("{folder}/{name}");
    fs::create_dir(folder).unwrap();
    fs::write(&file, &bytes).unwrap();
    let state = |launcher: &str| json!(hook.status(&[folder.to_owned()], launcher, platform)[0].state);
    let mut results = vec![state(launcher), state("")];
    for action in [HookAction::Remove, HookAction::Install, HookAction::Remove] {
        let used = if action == HookAction::Install { launcher } else { "" };
        if action == HookAction::Install {
            fs::write(&file, &bytes).unwrap();
        }
        results.push(json!(change_with(hook, action, folder, used, platform)));
        let digest = Sha256::digest(fs::read(&file).unwrap());
        results.push(json!(digest[..8].iter().map(|byte| format!("{byte:02x}")).collect::<String>()));
    }
    results
}
