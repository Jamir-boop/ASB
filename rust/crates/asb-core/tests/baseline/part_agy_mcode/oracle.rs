//! The modules of part 1E against `fixtures/agy-mcode.json`, which `fixtures/make-agy-mcode.mjs` made with the baseline modules.

use std::collections::BTreeSet;
use std::fs;
use std::sync::{LazyLock, Mutex};

use asb_core::agy::records::{
    AgyRecord, AgyState, agy_absolute_path, agy_chat_transcript_path, agy_parent_id, agy_record, agy_transcript_path,
    valid_agy_agent_name, valid_agy_title,
};
use asb_core::agy::request::{AnswerItem, Approval, Decision, DisplayItem, KeyOutcome, Question};
use asb_core::agy::rows::{AgyRowState, ScreenState, agy_thread};
use asb_core::agy::screen::{
    agy_screen_interrupted, answer_agy_in_kitty, approve_agy_in_kitty, match_agy_approval_screen,
};
use asb_core::agy::{mailbox, screen};
use asb_core::js::{self, Lossless, Units};
use asb_core::mcode::{console, kitty, live};
use asb_core::platform::Platform;
#[cfg(unix)]
use asb_core::platform::current_env;
#[cfg(unix)]
use asb_core::process::run_command;
use asb_core::process::{RunError, RunOptions, RunOutput};
use asb_core::sqlite::Row;
use asb_core::thread::{Thread, ThreadStatus};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde_json::{Map, Value, json};

use super::place::{Calls, Place, kitty_tools, live_record};

const UUID: &str = "01234567-89ab-4def-8123-456789abcdef";
const MVS: &str = "mvs_0123456789abcdef0123456789abcdef";
const HOME: &str = "/home/u";

static VALUES: LazyLock<Lossless> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agy-mcode.json");
    let file = std::env::var("ASB_AGY_MCODE").unwrap_or_else(|_| default.into());
    js::parse_lossless(&fs::read_to_string(file).unwrap()).unwrap()
});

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

fn lossless(units: Option<Units>) -> Lossless {
    units.map_or(Lossless::Null, Lossless::String)
}

/// The text of a console helper input.
fn json_text(value: &Lossless) -> Lossless {
    Lossless::String(Units::from(js::stringify_lossless(value).as_str()))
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

fn decision(value: &Lossless) -> Decision {
    match str(value).as_str() {
        "allow" => Decision::Allow,
        "allow_always" => Decision::AllowAlways,
        _ => Decision::Deny,
    }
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

/// Gives the screens of the row again, and the result with the calls.
#[cfg(target_os = "linux")]
fn replay(
    place: &Place,
    screens: &Lossless,
    run: impl FnOnce(&asb_core::agy::screen::KittyTools) -> KeyOutcome,
) -> Lossless {
    let screens = Mutex::new(list(screens).iter().map(str).collect::<Vec<_>>().into_iter());
    let calls = Calls::default();
    let next = || screens.lock().unwrap().next().ok_or_else(RunError::default);
    let tools = kitty_tools(HOME, &place.proc, &calls, next, |_, _| Ok(()));
    let result = match run(&tools) {
        KeyOutcome::Done => "done",
        KeyOutcome::Failed => "failed",
        KeyOutcome::Closed => "closed",
        KeyOutcome::NoForm => "no-form",
        KeyOutcome::Unknown => "unknown",
    };
    drop(tools);
    let calls: Vec<Vec<String>> = calls.take().into_iter().map(|args| args[3..].to_vec()).collect();
    json!({ "result": result, "calls": calls }).into()
}

#[cfg(target_os = "linux")]
fn kitty_place(id: &str) -> Place {
    let place = Place::new(&[(300, "kitty", 1), (400, "agy", 300)]);
    let fields = json!({ "state": "question", "stateAtMs": 1000, "event": null, "kittyWindowId": "7" });
    place.put(id, live_record(id), fields);
    place.write(&format!("{id}.ask.json"), "{\"askAtMs\":1000}");
    place
}

#[cfg(target_os = "linux")]
#[test]
fn the_keys_for_agy_are_the_keys_of_the_baseline() {
    let place = kitty_place(UUID);
    each("agyAnswers", |arguments| {
        let (questions, items) = (questions(&arguments[0]), answers(&arguments[1]));
        replay(&place, &arguments[2], |tools| answer_agy_in_kitty(&place.records, UUID, &questions, &items, tools))
    });
    each("agyApprovals", |arguments| {
        let (approval, decision) = (approval(&arguments[0]), decision(&arguments[1]));
        replay(&place, &arguments[2], |tools| approve_agy_in_kitty(&place.records, UUID, &approval, decision, tools))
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

#[cfg(target_os = "linux")]
#[test]
fn the_keys_for_mcode_are_the_keys_of_the_baseline() {
    let place = kitty_place(MVS);
    each("mcodeAnswers", |arguments| {
        let (questions, items, at_ms) = (questions(&arguments[0]), answers(&arguments[1]), Some(num(&arguments[2])));
        replay(&place, &arguments[3], |tools| {
            kitty::answer_mcode_in_kitty(&place.records, MVS, &questions, &items, at_ms, tools)
        })
    });
    each("mcodeApprovals", |arguments| {
        let (approval, decision) = (approval(&arguments[0]), decision(&arguments[1]));
        let at_ms = Some(num(&arguments[2]));
        replay(&place, &arguments[3], |tools| {
            kitty::approve_mcode_in_kitty(&place.records, MVS, &approval, decision, at_ms, tools)
        })
    });
}

#[test]
fn the_console_helper_gets_the_input_of_the_baseline() {
    let record = console_record();
    each("askExpects", |arguments| {
        let marks: BTreeSet<usize> = list(&arguments[2]).iter().map(|mark| num(mark) as usize).collect();
        json_text(&console::mcode_ask_expect(&questions(&arguments[0]), num(&arguments[1]) as usize, &marks))
    });
    each("messageInputs", |arguments| {
        let text = units(&arguments[0]);
        let input = console::mcode_message_input(&record, &text);
        Lossless::Array(vec![lossless(console::mcode_console_text(&text)), json_text(&input)])
    });
    each("answerInputs", |arguments| {
        let input = console::mcode_answer_input(&record, &questions(&arguments[0]), &answers(&arguments[1]));
        input.as_ref().map_or(Lossless::Null, json_text)
    });
    each("approvalInputs", |arguments| {
        let (tool, item) = (units(&arguments[0]), maybe(&arguments[1], item));
        let allow = decision(&arguments[2]) == Decision::Allow;
        json_text(&console::mcode_approval_input(&record, &tool, item.as_ref(), allow))
    });
    each("helperOutcomes", |arguments| {
        let run = |_: &str, _: &[&str], _: &str, _| Ok(Some(str(&arguments[0])));
        let result =
            console::run_console_helper(&Lossless::Null, "x.ps1", |_| Ok(None), run, console::HELPER_TIMEOUT).unwrap();
        json!({ "ok": result.ok, "reason": result.reason, "typed": result.typed, "complete": result.complete,
            "after": result.after })
        .into()
    });
}

/// The mcode process of the console tables.
fn console_record() -> AgyRecord {
    let mut record = super::place::record_of(&live_record(MVS));
    let process = record.process.as_mut().unwrap();
    (process.pid, process.start_ticks) = (4100, "134085888000000001".to_owned());
    record
}

fn status(status: &Option<ThreadStatus>) -> Value {
    status.as_ref().map_or(Value::Null, |status| json!({ "state": status.state, "reason": status.reason }))
}

/// The fields of a row that agy and mcode set, without the ones that have their default.
fn thread_json(thread: &Thread) -> Map<String, Value> {
    let fields = |thread: &Thread| {
        let time = js::number;
        let Value::Object(fields) = json!({
            "id": thread.id, "externalId": thread.external_id, "provider": thread.provider, "source": thread.source,
            "providerLabel": thread.provider_label, "surface": thread.surface, "title": thread.title, "cwd": thread.cwd,
            "projectName": thread.project_name, "model": thread.model, "archived": thread.archived,
            "createdAtMs": time(thread.created_at_ms), "updatedAtMs": time(thread.updated_at_ms),
            "transcriptActivityAtMs": time(thread.transcript_activity_at_ms), "canOpen": thread.can_open,
            "lifecycleRunning": thread.lifecycle_running, "agentStartedAtMs": time(thread.agent_started_at_ms),
            "agentActivityAtMs": thread.agent_activity_at_ms.map(time),
            "latestLifecycleKind": thread.latest_lifecycle_kind,
            "latestLifecycleAtMs": time(thread.latest_lifecycle_at_ms),
            "latestTaskEndedAtMs": time(thread.latest_task_ended_at_ms),
            "userQuestionBlocking": thread.user_question_blocking,
            "latestBlockingQuestionAtMs": time(thread.latest_blocking_question_at_ms),
            "awaitingUserInput": thread.awaiting_user_input,
            "latestUserQuestionAtMs": time(thread.latest_user_question_at_ms),
            "questionUnavailable": thread.question_unavailable, "live": thread.live, "canFocus": thread.can_focus,
            "cliNoTranscript": thread.cli_no_transcript,
            "cliProcessCheckAtMs": time(thread.cli_process_check_at_ms),
            "backgroundCommands": thread.background_commands, "backgroundAgents": thread.background_agents,
            "embeddedSubagentCount": thread.embedded_subagent_count,
            "embeddedSubagentUpdatedAtMs": time(thread.embedded_subagent_updated_at_ms),
            "isSubagent": thread.is_subagent, "parentThreadId": thread.parent_thread_id,
            "agentNickname": thread.agent_nickname, "agyStatus": status(&thread.agy_status),
            "mcodeStatus": status(&thread.mcode_status), "transcriptPath": thread.agy_transcript_path,
            "historyFile": thread.mcode_history_file,
        }) else {
            unreachable!()
        };
        fields
    };
    let default = fields(&Thread::default());
    fields(thread).into_iter().filter(|(key, value)| default[key] != *value).collect()
}

#[test]
fn agy_rows_are_the_rows_of_the_baseline() {
    each("agyRows", |arguments| {
        let record = super::place::record_of(&arguments[0].to_value());
        let row = |key: &str| arguments[1].get(key).unwrap();
        let screen =
            ScreenState { interrupted: is_true(row("interrupted")), form_shown: maybe(row("formShown"), is_true) };
        let state = AgyRowState {
            live: is_true(row("live")),
            transcript_at_ms: num(row("transcriptAtMs")),
            now_ms: num(row("nowMs")),
            can_focus: is_true(row("canFocus")),
            title: str(row("title")),
            screen,
            screen_check_at_ms: maybe(row("screenCheckAtMs"), num),
            home: HOME.to_owned(),
        };
        Value::Object(thread_json(&agy_thread(&record, &state))).into()
    });
}

/// The store of each row is a list of the rows of each statement: the SQL itself has tests with a real store.
#[cfg(target_os = "linux")]
#[test]
fn mcode_rows_are_the_rows_of_the_baseline() {
    use asb_core::mcode::rows::{McodeReader, McodeTools};

    let place = Place::new(&[(300, "kitty", 1), (400, "node", 300), (500, "node", 1)]);
    let store = crate::support::at(&place.home, "store");
    fs::create_dir_all(format!("{store}/v2/sqlite")).unwrap();
    fs::write(format!("{store}/v2/sqlite/runtime-state.sqlite"), "").unwrap();
    let identity = json!({ "agyPid": 400, "agyStartTicks": "4377321", "wtWindow": "asb-mcode-00000000" });
    place.write("mvs_00000000000000000000000000000001.wt.json", &identity.to_string());
    each("mcodeRows", |arguments| {
        let input = arguments[0].to_value();
        let rows = |key: &str| {
            let rows = input[key].as_array().unwrap().iter();
            Ok(rows.map(|row| Row(row.as_object().unwrap().clone())).collect::<Vec<_>>())
        };
        let records: Vec<AgyRecord> =
            input["records"].as_array().unwrap().iter().map(super::place::record_of).collect();
        let open = || input["open"].as_array().unwrap().iter().map(|id| id.as_str().unwrap().to_owned()).collect();
        let platform = match input["platform"].as_str().unwrap() {
            "linux" => Platform::Linux,
            "win32" => Platform::Windows,
            _ => Platform::MacOs,
        };
        let tools = McodeTools {
            platform,
            proc_dir: place.proc.clone(),
            records_dir: place.records.clone(),
            query: Box::new(|_, sql| match sql {
                sql if sql.contains("select session_id, workspace_dir") => rows("sessions"),
                sql if sql.contains("local_runtime_session_locks") => rows("locks"),
                sql if sql.contains("questionnaire_requests") => rows("questions"),
                sql if sql.contains("local_runtime_background_tasks") && input["failTasks"] == true => {
                    Err(rusqlite::Error::InvalidQuery)
                }
                sql if sql.contains("local_runtime_background_tasks") => rows("tasks"),
                _ => rows("children"),
            }),
            is_alive: Box::new(|pid| pid == 4242 || pid == 0),
            hook_records: Box::new(|()| records.clone()),
            start_of: Box::new(super::place::start_of),
            live_sessions: Box::new(|()| Some(open())),
            find_executable: Box::new(|_| Ok((input["wt"] == true).then(|| "C:\\wt.exe".to_owned()))),
            start: Box::new(|_, _, _| unreachable!()),
        };
        let now_ms = js::date_parse("2026-12-17T12:00:00Z").unwrap();
        let loaded = McodeReader::new(tools).load_store(&store, now_ms).unwrap();
        let row = |thread: &Thread| {
            let mut fields = thread_json(thread);
            if let Some(file) = fields.get_mut("historyFile") {
                *file = file.as_str().unwrap().strip_prefix(&place.home()).unwrap().into();
            }
            fields
        };
        json!(loaded.threads.iter().map(|thread| row(thread)).collect::<Vec<_>>()).into()
    });
}

#[test]
fn live_mcode_processes_and_folders_are_the_ones_of_the_baseline() {
    let script_of = |args: &[&str]| {
        let bytes = BASE64_STANDARD.decode(args.last().unwrap()).unwrap();
        let units: Vec<u16> = bytes.chunks(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
        String::from_utf16(&units).unwrap()
    };
    each("windowsScripts", |arguments| {
        let script = Mutex::new(None);
        let run = |_: &str, args: &[&str], _: &RunOptions| {
            *script.lock().unwrap() = Some(script_of(args));
            Ok(RunOutput::default())
        };
        match str(&arguments[0]).as_str() {
            "sessions" => drop(live::mcode_windows_sessions(&run)),
            "process" => drop(live::mcode_windows_process(5200, &run)),
            _ => {}
        }
        json!(script.into_inner().unwrap()).into()
    });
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
fn the_mcode_folder_and_the_kitty_line_of_the_doctor_are_the_ones_of_the_baseline() {
    let env_of = |value: &Lossless| {
        let value = value.to_value();
        let entries = value.as_object().unwrap().iter();
        entries.map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned())).collect()
    };
    each("mcodeDataDirs", |arguments| json!(live::mcode_data_dir(&env_of(&arguments[0]), HOME).unwrap()).into());

    let folder = tempfile::TempDir::new().unwrap();
    let program = crate::support::at(&folder, "kitty");
    fs::write(&program, "").unwrap();
    fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let env = crate::support::env(&[("PATH", folder.path().to_str().unwrap()), ("HOME", HOME)]);
    each("kittyDoctors", |arguments| {
        let read = |file: &str| {
            assert_eq!(file, "/home/u/.config/kitty/kitty.conf");
            maybe(&arguments[0], str).ok_or_else(|| std::io::ErrorKind::NotFound.into())
        };
        let line = screen::agy_kitty_doctor(&env, Platform::Linux, "/other", read).unwrap().unwrap();
        json!({ "status": line.status, "text": line.text, "advice": line.advice }).into()
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_resume_starts_the_programs_of_the_baseline() {
    use asb_core::resume::{ResumeReply, ResumeRow, ResumeTools, live_session_process, resume_session};

    let folder = tempfile::TempDir::new().unwrap();
    each("resumes", |arguments| {
        let row = arguments[0].to_value();
        let (file, data_dir) = (maybe(&arguments[1], str), str(&arguments[2]));
        let platform = match str(&arguments[3]).as_str() {
            "linux" => Platform::Linux,
            "win32" => Platform::Windows,
            _ => Platform::MacOs,
        };
        let missing: Vec<String> = list(&arguments[4]).iter().map(str).collect();
        let started = Mutex::new(Value::Null);
        let tools = ResumeTools {
            platform,
            home: HOME.to_owned(),
            proc_dir: folder.path().to_str().unwrap().to_owned(),
            env: crate::support::env(&[("PATH", "/bin"), ("CLAUDE_CONFIG_DIR", "/old")]),
            find_executable: Box::new(|name| {
                Ok((!missing.iter().any(|other| other == name)).then(|| format!("/bin/o'neil/{name}")))
            }),
            is_file: Box::new(|name| name != "/gone"),
            is_folder: Box::new(|name| name != "/gone"),
            start: Box::new(|program, args, env| {
                let env: Map<String, Value> = env.iter().map(|(name, value)| (name.clone(), json!(value))).collect();
                *started.lock().unwrap() = json!({ "program": program, "args": args, "env": env });
                Ok(())
            }),
        };
        let text = |key: &str| row[key].as_str().unwrap();
        let row = ResumeRow {
            provider: text("provider"),
            external_id: text("externalId"),
            cwd: text("cwd"),
            title: text("title"),
            pi_session_file: file.as_deref(),
        };
        let reply = resume_session(&row, &data_dir, &tools).unwrap();
        let started = started.lock().unwrap().clone();
        match reply {
            ResumeReply::Opened => json!({ "result": "opened", "started": started }),
            ResumeReply::Live => json!({ "result": "live", "started": started }),
            ResumeReply::Refused { message, code } => {
                assert_eq!(code, None);
                json!({ "result": "refused", "message": message, "started": started })
            }
        }
        .into()
    });
    let process = crate::support::at(&folder, "101");
    fs::create_dir(&process).unwrap();
    each("liveArgv", |arguments| {
        let argv: Vec<String> = list(&arguments[2]).iter().map(str).collect();
        fs::write(format!("{process}/cmdline"), argv.join("\0")).unwrap();
        let proc_dir = folder.path().to_str().unwrap();
        json!(live_session_process(&str(&arguments[0]), &str(&arguments[1]), proc_dir).unwrap()).into()
    });
}
