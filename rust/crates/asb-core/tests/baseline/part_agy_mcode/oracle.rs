//! The modules of part 1E against `fixtures/agy-mcode.json`.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use asb_core::agy::mailbox;
use asb_core::agy::records::{
    AgyRecord, AgyState, agy_absolute_path, agy_chat_transcript_path, agy_parent_id, agy_record, agy_transcript_path,
    valid_agy_agent_name, valid_agy_title,
};
use asb_core::agy::request::{AnswerItem, Approval, DisplayItem, Question};
use asb_core::agy::screen::{agy_screen_interrupted, match_agy_approval_screen};
use asb_core::js::{self, Lossless, Units};
use asb_core::mcode::{console, kitty, live};
#[cfg(unix)]
use asb_core::platform::current_env;
#[cfg(unix)]
use asb_core::process::run_command;
use asb_core::process::{RunOptions, RunOutput};
use serde_json::{Value, json};

const UUID: &str = "01234567-89ab-4def-8123-456789abcdef";
const HOME: &str = "/home/u";

static VALUES: LazyLock<Lossless> =
    LazyLock::new(|| js::parse_lossless(include_str!("../../fixtures/agy-mcode.json")).unwrap());

fn list(value: &Lossless) -> &[Lossless] {
    match value {
        Lossless::Array(items) => items,
        _ => panic!("{value:?} is no list"),
    }
}

/// Runs `result` with the arguments of each row of a table, and fails with every row whose last value differs.
fn each(table: &str, result: impl Fn(&[Lossless]) -> Lossless) {
    let rows = list(VALUES.get(table).unwrap());
    assert!(rows.len() > 4, "{table}");
    let show = |value: &Lossless| js::stringify_lossless(value);
    let failures: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            let (wanted, arguments) = list(row).split_last().unwrap();
            let got = result(arguments);
            let arguments = || show(&Lossless::Array(arguments.to_vec()));
            (got != *wanted).then(|| format!("{}\n  got    {}\n  wanted {}", arguments(), show(&got), show(wanted)))
        })
        .collect();
    let shown = failures[..failures.len().min(4)].join("\n");
    assert!(failures.is_empty(), "{table}: {} of {} differ\n{shown}", failures.len(), rows.len());
}

fn units(value: &Lossless) -> Units {
    match value {
        Lossless::String(text) => text.clone(),
        _ => panic!("{value:?} is no text"),
    }
}

fn str(value: &Lossless) -> String {
    units(value).to_string_lossy()
}

fn maybe<T>(value: &Lossless, read: impl Fn(&Lossless) -> T) -> Option<T> {
    (*value != Lossless::Null).then(|| read(value))
}

fn num(value: &Lossless) -> f64 {
    match value {
        Lossless::Number(number) => *number,
        _ => panic!("{value:?} is no number"),
    }
}

fn is_true(value: &Lossless) -> bool {
    *value == Lossless::Bool(true)
}

fn questions(value: &Lossless) -> Vec<Question> {
    let question = |value: &Lossless| Question {
        question: units(value.get("question").unwrap()),
        options: list(value.get("options").unwrap()).iter().map(|item| units(item.get("label").unwrap())).collect(),
        multi_select: is_true(value.get("multiSelect").unwrap()),
    };
    list(value).iter().map(question).collect()
}

fn answers(value: &Lossless) -> Vec<AnswerItem> {
    let answer = |value: &Lossless| AnswerItem {
        selected: list(value.get("selected").unwrap()).iter().map(units).collect(),
        other: value.get("other").map(units),
    };
    list(value).iter().map(answer).collect()
}

fn item(value: &Lossless) -> DisplayItem {
    DisplayItem { label: str(value.get("label").unwrap()), text: units(value.get("text").unwrap()) }
}

fn approval(value: &Lossless) -> Approval {
    let display = list(value.get("display").unwrap()).iter().map(item).collect();
    Approval { title: str(value.get("title").unwrap()), display }
}

fn state(record: &AgyRecord) -> &'static str {
    match record.state {
        AgyState::Idle => "idle",
        AgyState::Working => "working",
        AgyState::Question => "question",
        AgyState::Done => "done",
        AgyState::Failed => "failed",
    }
}

/// The JSON of a record that the reader accepted.
fn record_json(record: &AgyRecord) -> Value {
    let mut fields = json!({
        "conversationId": record.conversation_id, "workspace": record.workspace, "state": state(record),
        "stateAtMs": js::number(record.state_at_ms), "createdAtMs": js::number(record.created_at_ms),
        "agyPid": record.process.as_ref().map(|process| process.pid),
        "agyStartTicks": record.process.as_ref().map(|process| &process.start_ticks),
        "kittyWindowId": record.kitty_window_id, "kittyPid": record.kitty_pid, "kittyListenOn": record.kitty_listen_on,
        "background": record.background.then_some(true), "transcriptMtimePath": record.transcript_mtime_path,
        "event": record.event, "parentConversationId": record.parent_conversation_id, "agentName": record.agent_name,
    });
    fields.as_object_mut().unwrap().retain(|_, value| !value.is_null());
    fields
}

#[test]
fn agy_paths_titles_and_records_have_the_results_of_the_baseline() {
    each("agyPaths", |arguments| {
        let (path, id) = (str(&arguments[0]), maybe(&arguments[1], str));
        let chat = agy_chat_transcript_path(&path, id.as_deref(), HOME);
        json!([agy_absolute_path(&path), agy_transcript_path(&path, HOME), chat]).into()
    });
    each("agyTitles", |arguments| {
        let title = str(&arguments[0]);
        json!([valid_agy_title(&title), valid_agy_agent_name(&title)]).into()
    });
    each("agyParents", |arguments| json!(agy_parent_id(&str(&arguments[0]), UUID)).into());
    each("agyRecords", |arguments| {
        let value = arguments[0].to_value();
        let record = agy_record(&value, UUID, HOME);
        if let Some(record) = &record {
            // A number that is too large for a PID is 0.
            let mut wanted = value;
            if wanted["agyPid"].as_f64() > Some(f64::from(u32::MAX)) {
                wanted["agyPid"] = 0.into();
            }
            assert_eq!(record_json(record), wanted);
        }
        json!(record.is_some()).into()
    });
}

#[test]
fn agy_screens_and_texts_have_the_results_of_the_baseline() {
    each("agyInterrupts", |arguments| json!(agy_screen_interrupted(&str(&arguments[0]))).into());
    each("agyDialogs", |arguments| {
        let (screen, approval) = (str(&arguments[0]), approval(&arguments[1]));
        json!([false, true].map(|always| match_agy_approval_screen(&screen, &approval, always))).into()
    });
    let parts = |text: String| {
        let first = text.chars().next().unwrap();
        let count = text.chars().count();
        let repeats = js::utf16_len(&text) > 100 && text.chars().all(|char| char == first);
        if repeats { json!([first, count]) } else { json!([text, 1]) }
    };
    each("agyTexts", |arguments| {
        let text = str(&arguments[0]).repeat(num(&arguments[1]) as usize);
        let typed = |phone| Some(mailbox::typed_agy_text(&text, phone)).filter(|typed| !typed.is_empty());
        let [peer, phone] = [false, true].map(|phone| parts(typed(phone).unwrap_or_else(|| "-".to_owned())));
        json!([mailbox::safe_agy_text(&text), peer, phone]).into()
    });
}

#[test]
fn mcode_screens_have_the_results_of_the_baseline() {
    each("askViews", |arguments| {
        let view = kitty::mcode_ask_view(&str(&arguments[0]), &questions(&arguments[1]), num(&arguments[2]) as usize);
        match view {
            None => Lossless::Null,
            Some(kitty::AskView::List(marks)) => json!({ "marks": marks }).into(),
            Some(kitty::AskView::Text { typed, lines }) => {
                let entries = [("typed", Lossless::String(typed)), ("lines", json!(lines).into())];
                Lossless::Object(entries.map(|(key, value)| (Units::from(key), value)).into_iter().collect())
            }
        }
    });
    each("approvalViews", |arguments| {
        let item = maybe(&arguments[2], item);
        json!(kitty::mcode_approval_view(&str(&arguments[0]), &units(&arguments[1]), item.as_ref())).into()
    });
    each("saveRuleViews", |arguments| {
        json!(kitty::mcode_save_rule_view(&str(&arguments[0]), &units(&arguments[1]))).into()
    });
    each("toolLabels", |arguments| Lossless::String(kitty::mcode_tool_label(&units(&arguments[0]))));
    each("answerFits", |arguments| {
        json!(kitty::mcode_answer_fits(&questions(&arguments[0]), &answers(&arguments[1]))).into()
    });
}

/// The system language is a variable of the process, so each language has its own process.
#[cfg(unix)]
#[test]
fn an_other_text_is_compared_in_the_system_language_as_in_the_baseline() {
    const LANGUAGE: &str = "ASB_TEST_LANGUAGE";
    if let Ok(language) = std::env::var(LANGUAGE) {
        return other_texts_in(&language);
    }
    let rows = list(VALUES.get("languageFits").unwrap());
    let Lossless::Object(languages) = &list(&rows[0])[2] else { panic!("no languages") };
    for language in languages.keys().map(Units::to_string_lossy) {
        let mut env = current_env();
        env.insert(LANGUAGE.to_owned(), language.to_owned());
        env.insert("LC_ALL".to_owned(), if language == "C" { "C".to_owned() } else { format!("{language}.UTF-8") });
        let program = std::env::current_exe().unwrap();
        let test = std::thread::current();
        let args = ["--exact", test.name().unwrap(), "--nocapture"];
        let options = RunOptions { env: Some(&env), ..RunOptions::default() };
        let output = run_command(program.to_str().unwrap(), &args, &options)
            .unwrap_or_else(|error| panic!("{language}\n{}{}", error.stdout, error.stderr));
        assert!(output.stdout.contains("1 passed"), "{language}\n{}", output.stdout);
    }
}

#[cfg(unix)]
fn other_texts_in(language: &str) {
    let failures: Vec<String> = list(VALUES.get("languageFits").unwrap())
        .iter()
        .map(list)
        .filter(|row| {
            let fits = kitty::mcode_answer_fits(&questions(&row[0]), &answers(&row[1]));
            fits != is_true(row[2].get(language).unwrap())
        })
        .map(|row| js::stringify_lossless(&Lossless::Array(row.to_vec())))
        .collect();
    assert!(failures.is_empty(), "{} differ\n{}", failures.len(), failures[..failures.len().min(4)].join("\n"));
    if language != "lt_LT" {
        return;
    }
    let is_option = |label: String, other: String| {
        let question = Question { question: "x".into(), options: vec![label.as_str().into()], multi_select: false };
        !kitty::mcode_answer_fits(&[question], &[AnswerItem { selected: vec![], other: Some(other.as_str().into()) }])
    };
    let keeps_dot = |marks: String| is_option(format!("I{marks}x"), format!("i\u{307}{marks}x"));
    for range in list(VALUES.get("markClasses").unwrap()).iter().map(list) {
        let [first, last, class] = [0, 1, 2].map(|index| num(&range[index]) as u32);
        for mark in (first..=last).filter_map(char::from_u32) {
            let got = if keeps_dot(mark.to_string()) { 230 } else { u32::from(keeps_dot(format!("{mark}\u{300}"))) };
            assert_eq!(got, class, "{:x}", u32::from(mark));
        }
    }
}

#[test]
fn the_console_helper_output_has_the_results_of_the_baseline() {
    each("helperOutcomes", |arguments| {
        let run = |_: &str, _: &[&str], _: &str, _| Ok(Some(str(&arguments[0])));
        let result =
            console::run_console_helper(&Lossless::Null, "x.ps1", |_| Ok(None), run, console::HELPER_TIMEOUT).unwrap();
        json!({ "ok": result.ok, "reason": result.reason, "typed": result.typed, "complete": result.complete,
            "after": result.after })
        .into()
    });
}

#[test]
fn live_mcode_processes_and_folders_are_the_ones_of_the_baseline() {
    each("windowsSessions", |arguments| {
        let run =
            |_: &str, _: &[&str], _: &RunOptions| Ok(RunOutput { stdout: str(&arguments[0]), stderr: String::new() });
        json!(live::mcode_windows_sessions(&run).unwrap().into_iter().collect::<BTreeSet<_>>()).into()
    });
    each("mcodeProcesses", |arguments| {
        let processes = arguments[0].to_value();
        let read = |pid: u32, name: &str| {
            let process = processes.as_array().unwrap().iter().find(|process| process["pid"] == pid);
            let text = process.and_then(|process| process[name].as_str());
            text.map(str::to_owned).ok_or_else(|| std::io::ErrorKind::NotFound.into())
        };
        let Some(process) = live::mcode_process(600, read) else { return Lossless::Null };
        let mut fields = json!({
            "agyPid": process.identity.pid, "agyStartTicks": process.identity.start_ticks,
            "kittyWindowId": process.kitty_window_id, "kittyPid": process.kitty_pid,
            "kittyListenOn": process.kitty_listen_on,
        });
        fields.as_object_mut().unwrap().retain(|_, value| !value.is_null());
        fields.into()
    });
    each("mcodeBridgeIds", |arguments| json!(live::mcode_bridge_id(&str(&arguments[0]))).into());
}

#[test]
fn the_mcode_folder_is_the_one_of_the_baseline() {
    let env_of = |value: &Lossless| {
        let value = value.to_value();
        let entries = value.as_object().unwrap().iter();
        entries.map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned())).collect()
    };
    each("mcodeDataDirs", |arguments| json!(live::mcode_data_dir(&env_of(&arguments[0]), HOME).unwrap()).into());
}
