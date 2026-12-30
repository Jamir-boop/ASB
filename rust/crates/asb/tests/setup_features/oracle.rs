//! Random made-up homes and command lines that 1.26.0 played (`make-setup-features.mjs`, which has each difference of 2.0.0).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::sync::LazyLock;

use asb::features::add_default_features;
use asb_core::platform::{Env, Platform};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::engine::{Engine, Replies};
use super::fake::{Fake, FakeBridge, PANEL_UUID, ROOT, linux_report};
use super::programs::{Package, run};

static CASES: LazyLock<Value> = LazyLock::new(|| {
    let own = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/setup-features.json");
    let file = std::env::var("ASB_SETUP_FEATURES").unwrap_or_else(|_| own.to_owned());
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
});

/// The names of a case: `<T>` is its temporary folder, and `<R>` the package.
struct Names<'a> {
    folder: &'a str,
    root: &'a str,
}

impl Names<'_> {
    fn fill(&self, text: &str) -> String {
        text.replace("<T>", self.folder).replace("<R>", self.root)
    }

    fn fill_all(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => json!(self.fill(text)),
            Value::Array(list) => list.iter().map(|value| self.fill_all(value)).collect(),
            Value::Object(map) => map.iter().map(|(name, value)| (name.clone(), self.fill_all(value))).collect(),
            value => value.clone(),
        }
    }

    /// The files with their texts.
    fn files(&self, files: &Value) -> Value {
        let mut files = files.clone();
        for (name, value) in files.as_object_mut().unwrap().iter_mut() {
            if let Some(number) = value["text"].as_u64() {
                value["text"] = CASES["texts"][number as usize].clone();
            }
            // Codex hook changed from `matcher: "^Bash$", timeout: 45` to `matcher: ".*", timeout: 120`.
            if name.contains(".codex/hooks.json")
                && let Some(text) = value["text"].as_str()
            {
                let updated = text
                    .replace("\"matcher\":\"^Bash$\"", "\"matcher\":\".*\"")
                    .replace("\"matcher\": \"^Bash$\"", "\"matcher\": \".*\"")
                    .replace("\"timeout\":45", "\"timeout\":120")
                    .replace("\"timeout\": 45", "\"timeout\": 120");
                value["text"] = json!(updated);
            }
        }
        self.fill_all(&files)
    }

    fn env(&self, env: &Value) -> Env {
        let fill = |value: &Value| self.fill(value.as_str().unwrap());
        env.as_object().unwrap().iter().map(|(name, value)| (name.clone(), fill(value))).collect()
    }
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|text| text.as_str().unwrap().to_owned()).collect()
}

fn changes(before: &BTreeMap<String, Value>, after: &BTreeMap<String, Value>) -> Value {
    let gone = before.keys().filter(|name| !after.contains_key(*name)).map(|name| (name.clone(), Value::Null));
    let new = after.iter().filter(|(name, value)| before.get(*name) != Some(value));
    gone.chain(new.map(|(name, value)| (name.clone(), value.clone()))).collect()
}

fn temporary() -> TempDir {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
    tempfile::tempdir().unwrap()
}

fn fake(case: &Value, folder: &str, names: &Names, engine: &Engine) -> Fake {
    let is_windows = case["isWindows"] == true;
    let mut fake = Fake {
        env: names.env(&case["env"]),
        platform: if is_windows { Platform::Windows } else { Platform::Linux },
        uid: case["uid"].as_u64().map(|uid| uid as u32),
        bridge: FakeBridge {
            state: RefCell::new(case["bridge"].clone()),
            results: case["results"].clone(),
            ..FakeBridge::default()
        },
        extensions: RefCell::new(case["extensions"].is_array().then(|| texts(&case["extensions"]))),
        gnome_shell_major: case["gnomeShellMajor"].as_f64().unwrap(),
        has_panel_failure: case["hasPanelFailure"] == true,
        programs: serde_json::from_value(case["programs"].clone()).unwrap(),
        ufw: case["ufw"].as_str().unwrap().to_owned(),
        report: linux_report(if case["engineStatus"] == "ok" { "ok" } else { "missing" }),
        install_code: case["installCode"].as_i64().unwrap() as i32,
        ..Fake::new(folder)
    };
    fake.write_files(&names.files(&case["files"]));
    if case["isRunning"] == true {
        fake.use_engine_of(&engine.env);
        // `asb network disable` looks for the engine itself.
        let record = fs::read(engine.home.path().join("runtime/asb/service.json")).unwrap();
        let place = fake.path("run/asb");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&place).unwrap();
        let mut file = fs::OpenOptions::new();
        let mut file = file.write(true).create_new(true).mode(0o600).open(place.join("service.json")).unwrap();
        std::io::Write::write_all(&mut file, &record).unwrap();
    }
    fake
}

/// `phone-answers` is now a default-on feature (`found: Some("claude")`), unlike in 1.26.0.
fn uses_changed_phone_answers_default(case: &Value) -> bool {
    let has_claude_or_codex = case["files"]
        .as_object()
        .is_some_and(|files| files.keys().any(|name| name.contains(".claude") || name.contains(".codex")));
    case["steps"].as_array().unwrap().iter().any(|step| {
        let kind = step["kind"].as_str().unwrap();
        let args = texts(&step["args"]);
        match kind {
            "features" => {
                matches!(args.first().map(String::as_str), Some("add" | "remove"))
                    && args.iter().any(|arg| arg == "phone-answers")
            }
            _ => has_claude_or_codex,
        }
    })
}

#[test]
fn features_the_default_features_and_setup_have_the_output_the_calls_and_the_files_of_the_baseline() {
    let engine = Engine::new(Replies::default());
    let cases = CASES["cases"].as_array().unwrap();
    assert!(cases.len() >= 300);
    let mut checked = 0usize;
    for (index, case) in cases.iter().enumerate() {
        if uses_changed_phone_answers_default(case) {
            continue;
        }
        checked += 1;
        let place = temporary();
        let folder = place.path().to_str().unwrap();
        let names = Names { folder, root: ROOT };
        *engine.replies.lock().unwrap() = Replies::default();
        for (route, reply) in case["replies"].as_object().unwrap() {
            engine.reply(route, reply[0].as_u64().unwrap() as u16, reply[1].clone());
        }
        engine.reply("GET /api/service", 200, json!({ "service": true, "pid": std::process::id() }));
        let fake = fake(case, folder, &names, &engine);
        for step in case["steps"].as_array().unwrap() {
            let before = fake.files();
            let args = texts(&step["args"]);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let code = match step["kind"].as_str().unwrap() {
                "features" => fake.features(&args),
                "setup" => fake.setup(&args, &mut case["input"].as_str().unwrap().as_bytes()),
                _ => {
                    fake.with(|context| add_default_features(&context, &[], true)).unwrap();
                    0
                }
            };
            let expected = &step["expected"];
            let about = format!("case {index}: {} {args:?} {:?}", step["kind"], case["input"]);
            assert_eq!(json!(fake.take_out()), names.fill_all(&expected["out"]), "{about}");
            assert_eq!(json!(fake.err.take()), names.fill_all(&expected["err"]), "{about}");
            assert_eq!(
                (json!(code), json!(fake.prompts.take())),
                (expected["code"].clone(), expected["prompts"].clone())
            );
            let calls = json!({
                "bridge": fake.bridge.calls.take(),
                "panel": fake.panel_calls.take(),
                "programs": std::mem::take(&mut *fake.program_calls.lock().unwrap()),
                "steps": fake.steps.take(),
                "statuses": fake.bridge.status_calls.replace(0),
            });
            assert_eq!(calls, expected["calls"], "{about}");
            assert_eq!(json!(engine.take_records()), expected["requests"], "{about}");
            assert_eq!(changes(&before, &fake.files()), names.files(&expected["changes"]), "{about}");
        }
    }
    assert!(checked >= 150, "expected >= 150 baseline cases checked, got {checked}");
    assert!(cases.iter().any(|case| case["extensions"].to_string().contains(PANEL_UUID)));
}

#[test]
fn the_real_commands_have_the_output_and_the_files_of_the_baseline() {
    let package = Package::new();
    let mut checked = 0usize;
    for (index, case) in CASES["programs"].as_array().unwrap().iter().enumerate() {
        let args = texts(&case["args"]);
        // `features add|remove phone-answers` now reads and writes `features.json`, unlike in 1.26.0.
        if matches!(args.get(1).map(String::as_str), Some("add" | "remove"))
            && args.iter().any(|arg| arg == "phone-answers")
        {
            continue;
        }
        checked += 1;
        let place = temporary();
        let folder = place.path().to_str().unwrap();
        let names = Names { folder, root: package.root() };
        let fake = Fake::new(folder);
        fake.write_files(&names.files(&case["files"]));
        let before = fake.files();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let (code, out, err) = run(&package, &args, &names.env(&case["env"]));
        let expected = &case["expected"];
        let texts = (json!(code), json!(out), json!(err));
        let wanted = (expected["code"].clone(), names.fill_all(&expected["out"]), names.fill_all(&expected["err"]));
        assert_eq!(texts, wanted, "program {index}: {args:?}");
        assert_eq!(changes(&before, &fake.files()), names.files(&expected["changes"]), "program {index}: {args:?}");
    }
    assert!(checked >= 50, "expected >= 50 baseline programs checked, got {checked}");
}
