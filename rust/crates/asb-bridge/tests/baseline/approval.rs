//! `bridge/test/approval.test.ts`, and an engine that fails in the wait.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use asb_bridge::abort::AbortController;
use asb_bridge::approval::{Decision, MAX_SHOWN, shown, wait_for_answers, wait_for_decision, wait_for_question, whole};
use asb_bridge::engine_client::{EngineRuntime, engine_runtime};
use asb_core::js::{Lossless, Units};
use asb_core::platform::Platform;
use asb_core::requests::is_hidden;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::{ENGINE_TOKEN, FakeEngine, Reply, env, fake_engine, run, temporary, text, until};

const REQUEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DELAY: Duration = Duration::from_millis(20);

fn approval() -> Lossless {
    json!({ "kind": "tool", "title": "Allow a shell command?", "display": [{ "label": "Command", "text": "touch a.txt", "mono": true }],
        "note": true })
    .into()
}

/// `HIDDEN` is a rule in the port, so the class in the text of the baseline is read as one.
#[test]
fn hidden_is_the_same_character_class_as_scripts_asb_agent_mjs() {
    let source = include_str!("../../../../../bridge/src/approval.ts");
    let line = source.lines().find_map(|line| line.strip_prefix("export const HIDDEN = /")).unwrap();
    let class = line.strip_suffix("/;").unwrap().replace("\\u", "\\u{").replace("\\x", "\\x{");
    // `\x{00` and `\u{200b` get their closing mark after the digits.
    let mut pattern = String::new();
    let mut digits = 0;
    for char in class.chars() {
        if digits > 0 {
            digits -= 1;
            pattern.push(char);
            if digits == 0 {
                pattern.push('}');
            }
            continue;
        }
        pattern.push(char);
        if char == '{' {
            digits = if pattern.ends_with("u{") { 4 } else { 2 };
        }
    }
    let class = regex::Regex::new(&pattern).unwrap();
    for char in '\0'..=char::MAX {
        assert_eq!(is_hidden(char), class.is_match(char.encode_utf8(&mut [0; 4])), "{char:?}");
    }
}

#[test]
fn whole_and_shown_keep_the_asb_agent_rules_no_hidden_character_no_cut() {
    let is_whole = |text: &str| whole(&Units::from(text).into(), MAX_SHOWN);
    for mark in ['\u{202e}', '\u{200b}', '\u{85}'] {
        let text = format!("touch a{mark}.txt");
        assert!(!is_whole(&text));
        assert_eq!(shown(&(&*text).into(), MAX_SHOWN), "touch a.txt".into());
    }
    assert!(is_whole(&"a".repeat(4000)));
    assert!(!is_whole(&"a".repeat(4001)));
    assert!(is_whole("line one\n\tline two"));
    assert!(!whole(&Lossless::Number(5.0), MAX_SHOWN));
    assert_eq!(shown(&"a".repeat(10).as_str().into(), 5), "aaaa…".into());
}

/// An engine that opens the wait with `opened` and answers the polls from `polls`; then it answers `open`.
async fn engine_with(opened: Reply, polls: Vec<Reply>) -> (TempDir, FakeEngine, EngineRuntime) {
    let root = temporary("asb-approval-");
    let polls = RefCell::new(polls.into_iter());
    let folder = text(root.path());
    let engine = fake_engine(&folder, move |call| match &*call.route {
        "/api/agent/wait" => opened.clone(),
        _ => polls.borrow_mut().next().unwrap_or(Reply::Json(json!({ "state": "open" }))),
    });
    let engine = engine.await;
    let runtime = engine_runtime(&env(&[("XDG_RUNTIME_DIR", &text(root.path()))]), Platform::Linux).unwrap();
    (root, engine, runtime)
}

fn opened() -> Reply {
    Reply::Json(json!({ "wait": true, "requestId": REQUEST }))
}

async fn decide(runtime: Option<&EngineRuntime>) -> Option<Decision> {
    wait_for_decision(runtime, "opencode", "ses_one", approval(), &AbortController::default().signal(), DELAY).await
}

#[cfg(unix)]
#[test]
fn wait_for_decision_gives_allow_or_deny_only_for_an_answered_record_with_that_decision() {
    run(async {
        let deny = |note: Option<&str>| Some(Decision::Deny { note: note.map(Units::from) });
        for (reply, wanted) in [
            (json!({ "state": "answered", "decision": "allow" }), Some(Decision::Allow)),
            (json!({ "state": "answered", "decision": "allow_always" }), Some(Decision::AllowAlways)),
            (json!({ "state": "answered", "decision": "deny" }), deny(None)),
            (json!({ "state": "answered", "decision": "deny", "note": "Not now." }), deny(Some("Not now."))),
            (json!({ "state": "answered", "decision": "always" }), None),
            (json!({ "state": "answered", "decision": "deny", "note": 5 }), None),
            (json!({ "state": "answered" }), None),
            (json!({ "state": "closed" }), None),
            (json!({ "state": "other" }), None),
            (json!("not an object"), None),
        ] {
            let polls = vec![Reply::Json(json!({ "state": "open" })), Reply::Json(reply.clone())];
            let (_root, engine, runtime) = engine_with(opened(), polls).await;
            assert_eq!(decide(Some(&runtime)).await, wanted, "{reply}");
            // The first body is exact, then one poll for each reply, each with the source token.
            let calls = engine.calls.borrow();
            let seen: Vec<(&str, Value)> = calls.iter().map(|call| (&*call.route, call.json())).collect();
            let poll = format!("/api/agent/wait/{REQUEST}");
            let first = json!({ "provider": "opencode", "sessionKey": "ses_one", "approval": approval().to_value() });
            assert_eq!(seen, [("/api/agent/wait", first), (&*poll, json!({})), (&*poll, json!({}))]);
            assert!(calls.iter().all(|call| call.header("x-asb-source-token") == Some(ENGINE_TOKEN)));
        }
    });
}

#[cfg(unix)]
#[test]
fn wait_for_decision_gives_none_with_no_engine_a_refusal_wait_false_or_a_bad_request_id() {
    run(async {
        assert_eq!(decide(None).await, None);
        for reply in [
            Reply::Status(403),
            Reply::Status(404),
            Reply::Status(400),
            Reply::Json(json!({ "wait": false })),
            Reply::Json(json!({ "wait": true, "requestId": "short" })),
            Reply::Json(json!({ "wait": true })),
            Reply::Json(json!(["wait"])),
        ] {
            let (_root, engine, runtime) = engine_with(reply, vec![]).await;
            assert_eq!(decide(Some(&runtime)).await, None);
            assert_eq!(engine.calls.borrow().len(), 1);
        }
        // A 404 on a poll ends the wait at once.
        let (_root, engine, runtime) = engine_with(opened(), vec![Reply::Status(404)]).await;
        assert_eq!(decide(Some(&runtime)).await, None);
        assert_eq!(engine.calls.borrow().len(), 2);
    });
}

/// The baseline test replaces `fetch`. Here the engine cuts each reply, which is the same fault for the loop; one good answer sets the count to 0.
#[cfg(unix)]
#[test]
fn wait_for_decision_gives_none_when_the_engine_is_gone_for_3_polls_in_a_row() {
    run(async {
        let cut = || Reply::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{".to_vec());
        let polls = vec![cut(), cut(), Reply::Json(json!({ "state": "open" })), cut(), Reply::Raw(Vec::new()), cut()];
        let (_root, engine, runtime) = engine_with(opened(), polls).await;
        let start = Instant::now();
        assert_eq!(decide(Some(&runtime)).await, None);
        assert_eq!(engine.calls.borrow().len(), 1 + 6);
        assert!(start.elapsed() >= 4 * DELAY);
    });
}

#[cfg(unix)]
#[test]
fn the_signal_ends_a_held_poll_at_once_with_none() {
    run(async {
        let (_root, engine, runtime) = engine_with(opened(), vec![Reply::Never]).await;
        let controller = AbortController::default();
        let signal = controller.signal();
        let ask = || wait_for_decision(Some(&runtime), "opencode", "ses_one", approval(), &signal, DELAY);
        let aborted_at = Cell::new(None);
        let abort = async {
            until(|| (engine.calls.borrow().len() == 2).then_some(())).await;
            aborted_at.set(Some(Instant::now()));
            controller.abort();
        };
        let (result, ()) = tokio::join!(ask(), abort);
        assert_eq!(result, None);
        assert!(aborted_at.get().unwrap().elapsed() < Duration::from_millis(500));
        // An aborted signal starts nothing.
        assert_eq!(ask().await, None);
        assert_eq!(engine.calls.borrow().len(), 2);
    });
}

#[cfg(unix)]
#[test]
fn wait_for_answers_shares_the_poll_loop_and_returns_the_engine_answers_map() {
    run(async {
        let questions =
            json!([{ "question": "Pick one", "options": [{ "label": "A" }, { "label": "B" }], "multiSelect": false }]);
        let signal = AbortController::default().signal();
        let ask = async |answers: Value| {
            let polls = vec![
                Reply::Json(json!({ "state": "open" })),
                Reply::Json(json!({ "state": "answered", "answers": answers })),
            ];
            let (_root, engine, runtime) = engine_with(opened(), polls).await;
            let result =
                wait_for_answers(Some(&runtime), "opencode", "ses_one", questions.clone().into(), &signal).await;
            (result, Rc::clone(&engine.calls))
        };
        let (result, calls) = ask(json!({ "Pick one": "B", "__proto__": "x" })).await;
        let wanted = [("Pick one", "B"), ("__proto__", "x")].map(|(key, value)| (key.into(), value.into()));
        assert_eq!(result, Some(wanted.into_iter().collect()));
        let first = json!({ "provider": "opencode", "sessionKey": "ses_one", "question": { "questions": questions } });
        assert_eq!((calls.borrow().len(), calls.borrow()[0].json()), (3, first));
        assert_eq!(ask(json!({ "Pick one": 5 })).await.0, None);
        assert_eq!(ask(json!(["x"])).await.0, None);
    });
}

/// No baseline test in this file: the Codex questions have a list of answers.
#[cfg(unix)]
#[test]
fn wait_for_question_gives_only_a_checked_list_of_answers() {
    run(async {
        let ask = async |items: Value| {
            let polls = vec![Reply::Json(json!({ "state": "answered", "answerItems": items }))];
            let (_root, _engine, runtime) = engine_with(opened(), polls).await;
            let signal = AbortController::default().signal();
            let questions = json!([]).into();
            wait_for_question(Some(&runtime), "codex", "one", questions, &signal).await.map(|items| items.to_value())
        };
        let good = json!([{ "selected": ["A"], "other": "x" }, { "selected": [] }]);
        assert_eq!(ask(good.clone()).await, Some(good));
        for bad in [
            json!([]),
            json!([{ "selected": ["A"], "other": "" }]),
            json!([{ "selected": vec!["A"; 9] }]),
            json!(vec![json!({ "selected": [] }); 5]),
            json!(3),
        ] {
            assert_eq!(ask(bad.clone()).await, None, "{bad}");
        }
    });
}
