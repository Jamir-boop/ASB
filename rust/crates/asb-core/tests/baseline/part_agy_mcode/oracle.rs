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
use asb_core::js;
use asb_core::mcode::{console, kitty, live};
#[cfg(unix)]
#[cfg(unix)]
use asb_core::process::{RunOptions, RunOutput};
use serde_json::{Value, json};

const UUID: &str = "01234567-89ab-4def-8123-456789abcdef";
const HOME: &str = "/home/u";

static VALUES: LazyLock<Value> = LazyLock::new(|| js::parse(include_str!("../../fixtures/agy-mcode.json")).unwrap());

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

/// Runs `result` with the arguments of each row of a table, and fails with every row whose last value differs.
fn each(table: &str, result: impl Fn(&[Value]) -> Value) {
    let rows = list(&VALUES[table]);
    assert!(rows.len() > 4, "{table}");
    let failures: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            let (wanted, arguments) = list(row).split_last().unwrap();
            let got = result(arguments);
            (got != *wanted).then(|| format!("{}\n  got    {got}\n  wanted {wanted}", json!(arguments)))
        })
        .collect();
    let shown = failures[..failures.len().min(4)].join("\n");
    assert!(failures.is_empty(), "{table}: {} of {} differ\n{shown}", failures.len(), rows.len());
}

fn str(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn maybe<T>(value: &Value, read: impl Fn(&Value) -> T) -> Option<T> {
    (!value.is_null()).then(|| read(value))
}

fn num(value: &Value) -> usize {
    value.as_u64().unwrap() as usize
}

fn questions(value: &Value) -> Vec<Question> {
    let question = |value: &Value| Question {
        question: str(&value["question"]),
        options: list(&value["options"]).iter().map(|item| str(&item["label"])).collect(),
        multi_select: value["multiSelect"] == true,
    };
    list(value).iter().map(question).collect()
}

fn answers(value: &Value) -> Vec<AnswerItem> {
    let answer = |value: &Value| AnswerItem {
        selected: list(&value["selected"]).iter().map(str).collect(),
        other: value.get("other").map(str),
    };
    list(value).iter().map(answer).collect()
}

fn item(value: &Value) -> DisplayItem {
    DisplayItem { label: str(&value["label"]), text: str(&value["text"]) }
}

fn approval(value: &Value) -> Approval {
    let display = list(&value["display"]).iter().map(item).collect();
    Approval { title: str(&value["title"]), display }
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
        json!([agy_absolute_path(&path), agy_transcript_path(&path, HOME), chat])
    });
    each("agyTitles", |arguments| {
        let title = str(&arguments[0]);
        json!([valid_agy_title(&title), valid_agy_agent_name(&title)])
    });
    each("agyParents", |arguments| json!(agy_parent_id(&str(&arguments[0]), UUID)));
    each("agyRecords", |arguments| {
        let value = arguments[0].clone();
        let record = agy_record(&value, UUID, HOME);
        if let Some(record) = &record {
            // A number that is too large for a PID is 0.
            let mut wanted = value;
            if wanted["agyPid"].as_f64() > Some(f64::from(u32::MAX)) {
                wanted["agyPid"] = 0.into();
            }
            assert_eq!(record_json(record), wanted);
        }
        json!(record.is_some())
    });
}

#[test]
fn agy_screens_and_texts_have_the_results_of_the_baseline() {
    each("agyInterrupts", |arguments| json!(agy_screen_interrupted(&str(&arguments[0]))));
    each("agyDialogs", |arguments| {
        let (screen, approval) = (str(&arguments[0]), approval(&arguments[1]));
        json!([false, true].map(|always| match_agy_approval_screen(&screen, &approval, always)))
    });
    let parts = |text: String| {
        let first = text.chars().next().unwrap();
        let count = text.chars().count();
        let repeats = js::utf16_len(&text) > 100 && text.chars().all(|char| char == first);
        if repeats { json!([first, count]) } else { json!([text, 1]) }
    };
    each("agyTexts", |arguments| {
        let text = str(&arguments[0]).repeat(num(&arguments[1]));
        let typed = |phone| Some(mailbox::typed_agy_text(&text, phone)).filter(|typed| !typed.is_empty());
        let [peer, phone] = [false, true].map(|phone| parts(typed(phone).unwrap_or_else(|| "-".to_owned())));
        json!([mailbox::safe_agy_text(&text), peer, phone])
    });
}

#[test]
fn mcode_screens_have_the_results_of_the_baseline() {
    each("askViews", |arguments| {
        let view = kitty::mcode_ask_view(&str(&arguments[0]), &questions(&arguments[1]), num(&arguments[2]));
        match view {
            None => Value::Null,
            Some(kitty::AskView::List(marks)) => json!({ "marks": marks }),
            Some(kitty::AskView::Text { typed, lines }) => json!({ "typed": typed, "lines": lines }),
        }
    });
    each("approvalViews", |arguments| {
        let item = maybe(&arguments[2], item);
        json!(kitty::mcode_approval_view(&str(&arguments[0]), &str(&arguments[1]), item.as_ref()))
    });
    each("saveRuleViews", |arguments| json!(kitty::mcode_save_rule_view(&str(&arguments[0]), &str(&arguments[1]))));
    each("toolLabels", |arguments| kitty::mcode_tool_label(&str(&arguments[0])).into());
    each("answerFits", |arguments| json!(kitty::mcode_answer_fits(&questions(&arguments[0]), &answers(&arguments[1]))));
}

#[test]
fn the_console_helper_output_has_the_results_of_the_baseline() {
    each("helperOutcomes", |arguments| {
        let run = |_: &str, _: &[&str], _: &str, _| Ok(Some(str(&arguments[0])));
        let result =
            console::run_console_helper(&Value::Null, "x.ps1", |_| Ok(None), run, console::HELPER_TIMEOUT).unwrap();
        json!({ "ok": result.ok, "reason": result.reason, "typed": result.typed, "complete": result.complete,
            "after": result.after })
    });
}

#[test]
fn live_mcode_processes_and_folders_are_the_ones_of_the_baseline() {
    each("windowsSessions", |arguments| {
        let run =
            |_: &str, _: &[&str], _: &RunOptions| Ok(RunOutput { stdout: str(&arguments[0]), stderr: String::new() });
        json!(live::mcode_windows_sessions(&run).unwrap().into_iter().collect::<BTreeSet<_>>())
    });
    each("mcodeProcesses", |arguments| {
        let processes = &arguments[0];
        let read = |pid: u32, name: &str| {
            let process = processes.as_array().unwrap().iter().find(|process| process["pid"] == pid);
            let text = process.and_then(|process| process[name].as_str());
            text.map(str::to_owned).ok_or_else(|| std::io::ErrorKind::NotFound.into())
        };
        let Some(process) = live::mcode_process(600, read) else { return Value::Null };
        let mut fields = json!({
            "agyPid": process.identity.pid, "agyStartTicks": process.identity.start_ticks,
            "kittyWindowId": process.kitty_window_id, "kittyPid": process.kitty_pid,
            "kittyListenOn": process.kitty_listen_on,
        });
        fields.as_object_mut().unwrap().retain(|_, value| !value.is_null());
        fields
    });
    each("mcodeBridgeIds", |arguments| json!(live::mcode_bridge_id(&str(&arguments[0]))));
}

#[test]
fn the_mcode_folder_is_the_one_of_the_baseline() {
    let env_of = |value: &Value| {
        let entries = value.as_object().unwrap().iter();
        entries.map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned())).collect()
    };
    each("mcodeDataDirs", |arguments| json!(live::mcode_data_dir(&env_of(&arguments[0]), HOME).unwrap()));
}
