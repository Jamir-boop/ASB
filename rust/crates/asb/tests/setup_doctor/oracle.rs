//! Random os-release texts, systems, and command lines that 1.26.0 played (`make-setup-doctor.mjs`, which has each difference of 2.0.0).

use std::fs;
use std::sync::LazyLock;

use asb::distros::{Need, detect_family, install_command, parse_os_release};
use asb_core::hook_install::HookResult;
use asb_core::hook_install::agy::DoctorRow;
use asb_core::platform::Platform;
use serde_json::{Value, json};

use super::engine::{Engine, Replies};
use super::env_of;
use super::fake::{Fake, write_program};
use super::group::run_program;

static CASES: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("../fixtures/setup-doctor.json")).unwrap());

fn cases(name: &str) -> &'static [Value] {
    let cases = CASES[name].as_array().unwrap();
    assert!(cases.len() >= 200);
    cases
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|text| text.as_str().unwrap().to_owned()).collect()
}

/// The states and ids of the rows are `&'static str`.
fn fixed(value: &Value) -> &'static str {
    value.as_str().unwrap().to_owned().leak()
}

#[test]
fn os_release_texts_families_and_install_commands_are_the_ones_of_the_baseline() {
    for case in cases("releases") {
        let text = case["text"].as_str().unwrap();
        let release = parse_os_release(text);
        let values = json!(release.values.iter().map(|(name, value)| [name, value]).collect::<Vec<_>>());
        assert_eq!((&values, &json!(release.id_like)), (&case["values"], &case["idLike"]), "{text}");
        let (family, mode) = detect_family(&release, case["ostreeBooted"] == true);
        let found = (json!(family.map(|family| family.name)), json!(mode.as_str()));
        assert_eq!((&found.0, &found.1), (&case["family"], &case["mode"]), "{text}");
        let need = |name: &String| Need::ALL.into_iter().find(|need| need.name() == name).unwrap();
        let needs: Vec<Need> = texts(&case["needs"]).iter().map(need).collect();
        assert_eq!(json!(install_command(family, &needs, mode, "doas")), case["install"], "{case}");
    }
}

fn hooks(value: &Value) -> Option<Vec<HookResult>> {
    let hook = |row: &Value| HookResult { dir: row["dir"].as_str().unwrap().to_owned(), state: fixed(&row["state"]) };
    value.as_array().map(|rows| rows.iter().map(hook).collect())
}

/// The system of a case; `<T>` is its temporary folder.
fn system(case: &Value) -> (Fake, Value) {
    let platform = if case["isWindows"] == true { Platform::Windows } else { Platform::Linux };
    let mut fake = Fake::empty(platform);
    let folder = fake.path("").trim_end_matches('/').to_owned();
    let case: Value = serde_json::from_str(&case.to_string().replace("<T>", &folder)).unwrap();
    fake.install("bin", &texts(&case["programs"]).iter().map(String::as_str).collect::<Vec<_>>());
    fake.env = env_of(&case["env"]);
    fake.files = env_of(&case["files"]).into_iter().collect();
    let answers = case["answers"].as_object().unwrap();
    fake.programs = answers.iter().map(|(line, out)| (line.clone(), out.as_str().map(str::to_owned))).collect();
    for (name, text) in case["homeFiles"].as_object().unwrap() {
        let file = fake.folder.path().join("home").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        write_program(&file);
        fs::write(&file, text.as_str().unwrap()).unwrap();
    }
    fake.phone = Some(case["phone"].clone()).filter(|phone| !phone.is_null());
    fake.has_phone_part = case["hasPhonePart"] == true;
    fake.starts_bun = case["startsBun"] == true;
    (fake.claude, fake.codex) = (hooks(&case["claude"]), hooks(&case["codex"]));
    fake.pi = case["pi"].is_object().then(|| DoctorRow {
        id: "pi",
        level: fixed(&case["pi"]["status"]),
        text: fixed(&case["pi"]["detail"]).to_owned(),
    });
    (fake, case)
}

/// The questions to xdg-mime run at the same time, so their order can be another one.
fn sorted(mut calls: Vec<String>) -> Vec<String> {
    if let Some(first) = calls.iter().position(|line| line.starts_with("xdg-mime")) {
        calls[first..first + 2].sort();
    }
    calls
}

#[test]
fn doctor_prints_the_lines_and_the_json_of_the_baseline_and_runs_the_same_programs() {
    for case in cases("doctor") {
        let (fake, case) = system(case);
        let (code, lines) = fake.main(&[]);
        assert_eq!(lines, texts(&case["lines"]), "{case}");
        assert_eq!(json!(code), case["code"]);
        assert_eq!(sorted(fake.calls()), sorted(texts(&case["calls"])), "{case}");
        let mut data = fake.json();
        let checks = data["checks"].take();
        let checks = checks.as_array().unwrap();
        for check in checks {
            let line = format!("  {:<9}{}", check["status"].as_str().unwrap(), check["detail"].as_str().unwrap());
            assert!(lines.contains(&line), "{line}");
        }
        data["checks"] = json!(checks.len());
        // As texts, because the order of the keys counts.
        assert_eq!(data.to_string(), case["json"].to_string());
    }
}

#[test]
fn the_group_network_and_phone_commands_have_the_output_and_the_requests_of_the_baseline() {
    for case in cases("commands") {
        let replies = case["replies"].as_object().unwrap().iter();
        let reply = |reply: &Value| (reply[0].as_u64().unwrap() as u16, reply[1].clone());
        let engine = Engine::new(replies.map(|(route, value)| (route.clone(), reply(value))).collect::<Replies>());
        if case["isRunning"] == false {
            fs::remove_file(engine.home.path().join("runtime/asb/service.json")).unwrap();
        }
        let args = texts(&case["args"]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let locale = [("LC_ALL", case["locale"].as_str().unwrap()), ("TZ", "America/Lima")];
        let (code, out, err) = run_program(&engine, &args, &locale, case["input"].as_str().unwrap());
        assert_eq!((json!(out), json!(err)), (case["out"].clone(), case["err"].clone()), "{case}");
        assert_eq!(
            (json!(code), json!(engine.take_records())),
            (case["code"].clone(), case["requests"].clone()),
            "{case}"
        );
    }
}
