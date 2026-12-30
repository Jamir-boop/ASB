//! `test/next-step-answer.test.mjs`: the reader. The row, the answer route, the gateway, and the group go with those modules.

use asb_core::claude::desktop::ClaudeReader;
use asb_core::claude::question::WRAP_UP_ASK_CHARS;
use asb_core::js;
use asb_core::thread::Thread;
use serde_json::{Value, json};

use super::fixture::*;

const CLI: &str = "11111111-1111-4111-8111-111111111111";
const ASK: &str = "Synthetic wrap-up ask: which way?";
/// The first 32 digits of the SHA-256 of `next-step`, NUL, `CLI`, NUL, and `wrap-1`.
const REQUEST_ID: &str = "bc37dda938321e043d58695e69d12da2";

fn asked(ask: &str, actions: Value) -> Value {
    wrap_up(-30_000, "wrap-1", json!({ "ask": ask, "actions": actions }))
}

/// The next-step question of a transcript, and the text of its signals.
fn card(records: &Value, is_on: bool) -> (Option<Value>, String) {
    let reader = ClaudeReader::default();
    reader.use_question_text(is_on);
    let signals = reader.parse_signals(&jsonl(records)).unwrap();
    let text = format!("{signals:?}");
    let thread = Thread { cli_session_id: CLI.into(), pending_tools: signals.pending_tools, ..Thread::default() };
    (reader.next_step_question(&thread).map(|question| question.to_json().to_value()), text)
}

#[test]
fn the_reader_keeps_the_ask_reply_labels_and_app_actions_in_memory_only_only_while_question_text_is_on() {
    let actions = json!([{ "label": "Go on" }, { "label": "Stop here" }, { "label": "Commit", "action": "commit" }]);
    let asked = asked(ASK, actions);
    let records = json!([prompt(-60_000), asked]);
    // The switch off: no card.
    assert_eq!(card(&records, false).0, None);
    // Before the wrap-up result, the turn still runs: no card.
    assert_eq!(card(&json!([prompt(-60_000), asked[0]]), true).0, None);
    let (question, signals) = card(&records, true);
    let options = json!([{ "label": "Go on", "description": "" }, { "label": "Stop here", "description": "" }]);
    let wanted = json!({
        "requestId": REQUEST_ID, "kind": "next-step", "appActions": ["Commit"], "ask": ASK,
        "questions": [{
            "question": ASK, "header": "", "options": options, "multiSelect": false, "allowOther": true,
        }],
    });
    assert_eq!(question, Some(wanted));
    // The signals keep the pending tool textless: the ask text never rides on the row state or a saved record.
    assert!(!signals.contains("Synthetic wrap-up ask"));
}

#[test]
fn a_wrap_up_with_no_ask_gives_no_card_a_later_user_turn_clears_it_and_the_ask_and_labels_are_limited() {
    let question = |ask: &str, actions: Value| card(&json!([prompt(-60_000), asked(ask, actions)]), true).0;
    assert_eq!(question("   ", json!([])), None);
    assert_eq!(card(&json!([prompt(-60_000), wrap_up(-30_000, "wrap-1", json!({}))]), true).0, None);
    assert_eq!(card(&json!([prompt(-60_000), asked(ASK, json!([])), prompt(-10_000)]), true).0, None);
    // An ask of 2500 code points is cut to 2000.
    let long = question(&"é".repeat(2500), json!([])).unwrap();
    assert_eq!(long["questions"][0]["question"].as_str().unwrap().chars().count(), WRAP_UP_ASK_CHARS);
    // Labels: an empty, a too-long, and a duplicate label give no entry; at most 8.
    let mut labels = vec!["A".to_owned(), "A".to_owned(), String::new(), "x".repeat(201)];
    labels.extend((0..9).map(|index| format!("L{index}")));
    let actions = labels.iter().map(|label| json!({ "label": label })).collect();
    let limited = question(ASK, actions).unwrap();
    let options = limited["questions"][0]["options"].as_array().unwrap();
    let labels: Vec<&str> = options.iter().map(|option| option["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["A", "L0", "L1", "L2", "L3", "L4", "L5", "L6"]);
    // No actions: an empty option list, Other only.
    assert_eq!(question(ASK, json!([])).unwrap()["questions"][0]["options"], json!([]));
}

/// No baseline test has this: the lossless parser has a limit for the depth, and the record is a good one for Node.js.
#[test]
fn a_wrap_up_with_a_very_deep_value_keeps_its_question() {
    let reader = ClaudeReader::default();
    reader.use_question_text(true);
    let text = jsonl(&asked(ASK, json!("DEEP")));
    let text = text.replace(r#""DEEP""#, &format!("{}{}", "[".repeat(1500), "]".repeat(1500)));
    let signals = reader.parse_signals(&text).unwrap();
    let thread = Thread { cli_session_id: CLI.into(), pending_tools: signals.pending_tools, ..Thread::default() };
    let question = reader.next_step_question(&thread).unwrap().to_json().to_value();
    assert_eq!(question["ask"], ASK);
}

/// No baseline test has this: the ask keeps a lone surrogate, and a label has U+FFFD in its place, so two labels can become one. The phone sends
/// U+FFFD back, and an answer must have the same label.
#[test]
fn a_next_step_question_keeps_the_lone_surrogate_of_its_ask_and_not_of_its_labels() {
    let reader = ClaudeReader::default();
    reader.use_question_text(true);
    let actions = json!([{ "label": "ONE" }, { "label": "TWO" }, { "label": "ONE" }, { "label": "ONE", "action": 1 }, { "label": "x" }]);
    let text = jsonl(&asked(&format!("ASK{}", "x".repeat(WRAP_UP_ASK_CHARS)), actions));
    let text = text.replace("ASK", r"\ud83d").replace("ONE", r"x\ud83d").replace("TWO", r"x\ud83e");
    let signals = reader.parse_signals(&text).unwrap();
    let thread = Thread { cli_session_id: CLI.into(), pending_tools: signals.pending_tools, ..Thread::default() };
    let ask = format!(r#""\ud83d{}""#, "x".repeat(WRAP_UP_ASK_CHARS - 1));
    let option = |label: &str| format!(r#"{{"label":"{label}","description":""}}"#);
    let options = format!("[{},{}]", option("x\u{fffd}"), option("x"));
    let wanted = format!(
        r#"{{"requestId":"{REQUEST_ID}","kind":"next-step","appActions":["x�"],"ask":{ask},"questions":[{{"question":{ask},"header":"","options":{options},"multiSelect":false,"allowOther":true}}]}}"#
    );
    assert_eq!(js::stringify_lossless(&reader.next_step_question(&thread).unwrap().to_json()), wanted);
}
