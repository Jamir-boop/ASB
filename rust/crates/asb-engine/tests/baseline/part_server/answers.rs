//! The answers to questions and approvals: `claude-questions.test.mjs`, `phone-approvals.test.mjs`, `next-step-answer.test.mjs`, `phone-members.test.mjs`,
//! and `question-text.test.mjs`. The scans that close a request have their tests with the readers.

use asb_core::js::Lossless;
use asb_core::local_http::DEFAULT_BODY_LIMIT;
use asb_engine::gateway::PeerReply;

use super::messages::{device, hello, message};
use super::questions::{approval, ask, tool};
use super::*;

const CLOSED: &str = "This question is closed.";
const REPLACED: &str = "Replaced by a newer request.";
const NOT_LIVE: &str = "Open the session on the PC to answer.";
const NO_RELAY: &str = "Cannot send now: the ASB message relay is not running on the PC.";
const NEXT: &str = "ffffffffffffffffffffffffffffffff";
const MEMBER: &str = "m:0123456789abcdef:one";

fn row_of(provider: &str) -> Value {
    json!({ "id": "one", "provider": provider, "externalId": "key" })
}

fn claude() -> Value {
    json!({ "id": "one", "provider": "claude-desktop-code", "surface": "app", "hidden": { "cliSessionIds": ["key"] } })
}

fn next_step() -> Value {
    let options = json!([{ "label": "Go on", "description": "" }, { "label": "Stop here", "description": "" }]);
    let question =
        json!({ "question": "Which way?", "header": "", "options": options, "multiSelect": false, "allowOther": true });
    json!({ "kind": "next-step", "requestId": NEXT, "questions": [question], "ask": "Which way?", "live": true, "appActions": ["Commit"] })
}

fn next_row() -> Value {
    let mut row = claude();
    row["reference"] = "asb:1/made-up/one".into();
    row["hidden"]["nextStep"] = next_step();
    row
}

async fn start(threads: Value) -> Engine {
    let engine = setup("questions phone relay bind typed group", threads).start().await;
    for switch in ["answer", "approve", "message"] {
        engine.fakes.turn(switch, true);
    }
    engine
}

fn choose(id: &str, label: &str) -> Value {
    json!({ "requestId": id, "answers": [{ "selected": [label] }] })
}

fn decide(id: &str, decision: &str) -> Value {
    json!({ "requestId": id, "decision": decision })
}

fn asks(provider: &str, questions: Value) -> Value {
    json!({ "provider": provider, "sessionKey": "key", "question": { "questions": questions } })
}

fn reply(reply: &PeerReply) -> (u16, Value) {
    (reply.status, reply.body.to_value())
}

fn error(text: &str) -> Value {
    json!({ "error": text })
}

impl Engine {
    async fn answer(&self, row: &str, body: &Value) -> (u16, Value) {
        self.answer_as(row, body, &[]).await
    }

    async fn answer_as(&self, row: &str, body: &Value, headers: Headers<'_>) -> (u16, Value) {
        let answer = self.post_with(&format!("/api/threads/{row}/answer"), &js::stringify(body), headers).await;
        assert_eq!(answer.header("cache-control"), Some("no-store"));
        (answer.status, answer.json())
    }

    async fn answer_member(&self, row: &str, body: &Value) -> (u16, Value) {
        let answer = self.server.answer_local_thread(row, Lossless::from(body.clone()), None);
        reply(&answer.expect("the service `questions`").await.unwrap())
    }
}

fn done() -> (u16, Value) {
    (200, json!({ "answered": true }))
}

/// `claude-questions.test.mjs` 443
#[test]
fn the_answer_route_checks_the_answer_against_the_stored_questions_and_builds_the_claude_answers() {
    run(async {
        let engine = start(json!([claude()])).await;
        let question = |text: &str, labels: &[&str], is_multi: bool| {
            let options: Vec<Value> = labels.iter().map(|label| json!({ "label": label })).collect();
            json!({ "question": text, "options": options, "multiSelect": is_multi })
        };
        let one = question("Synthetic question?", &["A", "B"], false);
        let color = question("Color?", &["A", "B", "C"], true);
        let size = question("Size?", &["Small", "Large"], false);
        let both = asks("claude", json!([color, size]));
        for (body, answers, wanted) in [
            (&asks("claude", json!([one])), json!([{ "selected": ["B"] }]), json!({ "Synthetic question?": "B" })),
            (
                &both,
                json!([{ "selected": ["A", "B"] }, { "selected": ["Large"] }]),
                json!({ "Color?": "A, B", "Size?": "Large" }),
            ),
            (
                &both,
                json!([{ "selected": [], "other": "Teal\tand\nnavy" }, { "selected": [], "other": "Medium" }]),
                json!({ "Color?": "Teal\tand\nnavy", "Size?": "Medium" }),
            ),
            (
                &asks("claude", json!([color])),
                json!([{ "selected": ["C", "A"], "other": "and teal" }]),
                json!({ "Color?": "C, A, and teal" }),
            ),
        ] {
            let id = engine.open(body).await;
            assert_eq!(engine.answer("one", &json!({ "requestId": id, "answers": answers })).await, done());
            assert_eq!(engine.wait(&id).await["answers"], wanted);
        }
        let id = engine.open(&both).await;
        let large = json!({ "selected": ["Large"] });
        let a = json!({ "selected": ["A"] });
        for answers in [
            json!([a]),
            json!([a, { "selected": ["Huge"] }]),
            json!([{ "selected": ["A", "A"] }, large]),
            json!([a, { "selected": ["Small", "Large"] }]),
            json!([a, { "selected": ["Large"], "other": "x" }]),
            json!([a, { "selected": [] }]),
            json!([{ "selected": [] }, large]),
            json!([{ "selected": ["A"], "extra": 1 }, large]),
            json!([a, { "selected": [], "other": "" }]),
            json!([a, { "selected": [], "other": "x".repeat(2001) }]),
            json!([a, { "selected": [], "other": "Bell\u{7}" }]),
            json!([a, { "other": "x" }]),
            json!([a, null]),
            json!([a, large, large]),
            json!({}),
            json!("x"),
        ] {
            let answer = engine.answer("one", &json!({ "requestId": id, "answers": answers })).await;
            assert_eq!(answer, (400, error("Invalid answer.")), "{answers}");
        }
        for body in [
            json!({ "requestId": id }),
            json!({ "answers": [] }),
            json!({ "requestId": id, "answers": [], "extra": 1 }),
            json!({ "requestId": 1, "answers": [] }),
        ] {
            assert_eq!(engine.answer("one", &body).await.0, 400, "{body}");
        }
        for (body, status) in [("{bad", 400), (&*"x".repeat(DEFAULT_BODY_LIMIT + 1), 413)] {
            assert_eq!(engine.post_with("/api/threads/one/answer", body, &[]).await.status, status);
        }
        assert!(engine.is_open("claude", "key"));
        let good = json!({ "requestId": id, "answers": [a, large] });
        for header in [("origin", "http://evil.example"), ("sec-fetch-site", "cross-site")] {
            let answer = engine.post_with("/api/threads/one/answer", &js::stringify(&good), &[header]).await;
            assert_eq!(answer.status, 403);
        }
        assert_eq!(engine.answer("none", &good).await, (404, error("Thread not found")));
        assert_eq!(engine.answer("one", &choose(&"0".repeat(32), "A")).await, (409, error(CLOSED)));
        engine.fakes.turn("answer", false);
        let phone: Headers<'_> = &[("x-asb-phone-device-id", "phone-1")];
        assert_eq!(engine.answer_as("one", &good, phone).await, (409, error(CLOSED)));
        engine.fakes.turn("answer", true);
        assert_eq!(engine.answer("one", &good).await, done());
        assert_eq!(engine.answer("one", &good).await, (409, error(CLOSED)));
        let id = engine.open(&both).await;
        engine.requests().close(&id);
        assert_eq!(engine.answer("one", &choose(&id, "A")).await, (409, error(CLOSED)));
        // The upper limits: four answers with 2,000 characters each.
        let four: Vec<Value> = (0..4).map(|number| question(&format!("Question {number}?"), &["A"], false)).collect();
        let id = engine.open(&asks("claude", json!(four))).await;
        let typed = json!({ "selected": [], "other": "é".repeat(2000) });
        assert_eq!(engine.answer("one", &json!({ "requestId": id, "answers": vec![typed; 4] })).await, done());
        assert_eq!(engine.wait(&id).await["answers"]["Question 3?"], "é".repeat(2000));
        assert_eq!(engine.get("/api/threads/one/answer").await.status, 405);
        assert_eq!(engine.count_of("deliver"), 0);
    });
}

/// `phone-approvals.test.mjs` 719
#[test]
fn the_answer_route_checks_a_decision_against_the_open_approval_of_its_row() {
    run(async {
        let engine = start(json!([claude()])).await;
        let id = engine.open(&tool("claude", "key")).await;
        for body in [
            decide(&id, "maybe"),
            json!({ "requestId": id, "decision": "allow", "note": "x" }),
            json!({ "requestId": id, "decision": "deny", "note": "" }),
            json!({ "requestId": id, "decision": "deny", "note": "n".repeat(501) }),
            json!({ "requestId": id, "decision": "deny", "note": "a\u{1b}" }),
            json!({ "requestId": id, "decision": "deny", "note": 1 }),
            json!({ "requestId": id, "decision": "allow", "extra": 1 }),
            json!({ "requestId": id, "decision": "allow", "answers": [] }),
            json!({ "decision": "allow" }),
        ] {
            assert_eq!(engine.answer("one", &body).await, (400, error("Invalid answer.")), "{body}");
        }
        for body in [choose(&id, "A"), decide(&"0".repeat(32), "allow")] {
            assert_eq!(engine.answer("one", &body).await, (409, error(CLOSED)));
        }
        engine.fakes.turn("approve", false);
        let phone: Headers<'_> = &[("x-asb-phone-device-id", "phone-1")];
        assert_eq!(engine.answer_as("one", &decide(&id, "allow"), phone).await, (409, error(CLOSED)));
        engine.fakes.turn("approve", true);
        let note = "n".repeat(500);
        let deny = json!({ "requestId": id, "decision": "deny", "note": note });
        assert_eq!(engine.answer("one", &deny).await, done());
        assert_eq!(engine.wait(&id).await, json!({ "state": "answered", "decision": "deny", "note": note }));
        assert_eq!(engine.answer("one", &decide(&id, "allow")).await, (409, error(CLOSED)));
        // A note only for a request that takes one.
        let mut plain = tool("claude", "key");
        plain["approval"]["note"] = false.into();
        let id = engine.open(&plain).await;
        let deny = json!({ "requestId": id, "decision": "deny", "note": "x" });
        assert_eq!(engine.answer("one", &deny).await, (400, error("Invalid answer.")));
        assert_eq!(engine.answer("one", &decide(&id, "deny")).await, done());
        let id = engine.open(&tool("claude", "key")).await;
        // This approval has no permanent answer.
        assert_eq!(engine.answer("one", &decide(&id, "allow_always")).await, (400, error("Invalid answer.")));
        assert_eq!(engine.answer("one", &decide(&id, "allow")).await, done());
        assert_eq!(engine.wait(&id).await, json!({ "state": "answered", "decision": "allow" }));
        let id = engine.open(&tool("claude", "key")).await;
        engine.requests().close(&id);
        assert_eq!(engine.answer("one", &decide(&id, "allow")).await, (409, error(CLOSED)));
        let asked = engine.open(&ask("claude", "key")).await;
        assert_eq!(engine.answer("one", &decide(&asked, "allow")).await, (409, error(CLOSED)));
    });
}

/// `phone-approvals.test.mjs` 759
#[test]
fn on_windows_a_question_answer_and_an_approval_go_only_to_the_hook_wait_never_to_the_relay() {
    run(async {
        let setup = setup("questions relay bind", json!([claude()]));
        let engine = setup.start_with(|_, options| options.platform = Platform::Windows).await;
        engine.fakes.turn("answer", true);
        engine.fakes.turn("approve", true);
        let asked = engine.open(&ask("claude", "key")).await;
        assert_eq!(engine.answer("one", &choose(&asked, "A")).await, done());
        assert_eq!(engine.wait(&asked).await["answers"], json!({ "Synthetic question?": "A" }));
        let held = engine.open(&tool("claude", "key")).await;
        assert_eq!(engine.answer("one", &decide(&held, "allow")).await, done());
        assert_eq!(engine.wait(&held).await, json!({ "state": "answered", "decision": "allow" }));
        assert_eq!((engine.count_of("bind"), engine.count_of("deliver")), (0, 0));
    });
}

/// `phone-approvals.test.mjs` 848
#[test]
fn a_session_with_a_question_and_an_approval_takes_each_answer_by_its_own_id() {
    run(async {
        let engine = start(json!([claude()])).await;
        let (asked, held) = (engine.open(&ask("claude", "key")).await, engine.open(&tool("claude", "key")).await);
        let newer = engine.open(&ask("claude", "key")).await;
        assert_eq!(engine.answer("one", &choose(&asked, "A")).await, (409, error(REPLACED)));
        let newer_held = engine.open(&tool("claude", "key")).await;
        assert_eq!(engine.answer("one", &decide(&held, "deny")).await, (409, error(REPLACED)));
        let (choice, decision) = (choose(&newer, "A"), decide(&newer_held, "allow"));
        let (first, second) = tokio::join!(engine.answer("one", &choice), engine.answer("one", &decision));
        assert_eq!((first, second), (done(), done()));
        let wanted = json!({ "state": "answered", "answers": { "Synthetic question?": "A" }, "answerItems": [{ "selected": ["A"] }] });
        assert_eq!(engine.wait(&newer).await, wanted);
        assert_eq!(engine.wait(&newer_held).await, json!({ "state": "answered", "decision": "allow" }));
        // An answered request is closed, not replaced.
        assert_eq!(engine.answer("one", &choice).await, (409, error(CLOSED)));
    });
}

/// `phone-approvals.test.mjs` 625
#[test]
fn a_request_of_each_provider_and_kind_gives_the_same_row_field_and_takes_the_same_answer_body() {
    run(async {
        let answered = |question: &str| json!({ "state": "answered", "answers": { question: "A" }, "answerItems": [{ "selected": ["A"] }] });
        for provider in ["claude", "codex", "opencode", "antigravity", "mcode"] {
            let engine = start(json!([if provider == "claude" { claude() } else { row_of(provider) }])).await;
            engine.reply_to("typed", "done".into());
            let row = async || engine.get("/api/dashboard?text=1").await.json()["threads"][0].clone();
            let held = engine.open(&tool(provider, "key")).await;
            if provider == "antigravity" {
                assert_eq!(row().await.get("approval"), None);
                engine.requests().set_on_screen(&held, true);
            }
            let mut wanted = approval();
            wanted["requestId"] = json!(held);
            let shown = row().await;
            assert_eq!((&shown["approval"], shown.get("question")), (&wanted, None), "{provider}");
            let deny = json!({ "requestId": held, "decision": "deny", "note": "Synthetic reason" });
            let (reply, end) = tokio::join!(engine.answer("one", &deny), engine.wait(&held));
            assert_eq!(reply, done(), "{provider}");
            assert_eq!(
                end,
                json!({ "state": "answered", "decision": "deny", "note": "Synthetic reason" }),
                "{provider}"
            );
            let asked = engine.open(&ask(provider, "key")).await;
            let shown = row().await;
            assert_eq!((&shown["question"]["requestId"], shown.get("approval")), (&json!(asked), None), "{provider}");
            assert_eq!(engine.answer("one", &choose(&asked, "A")).await, done(), "{provider}");
            assert_eq!(engine.wait(&asked).await, answered("Synthetic question?"), "{provider}");
            assert!(!engine.is_open(provider, "key"));
        }
        // The path of an older client: open, the card on the row, the answer, and its poll.
        let engine = start(json!([claude()])).await;
        let questions = json!([{ "question": "Old?", "options": [{ "label": "A" }] }]);
        let old = engine.post("/api/agent/claude-wait", &json!({ "sessionId": "key", "questions": questions })).await;
        let id = str(&old.json()["requestId"]).to_owned();
        let row = engine.get("/api/dashboard?text=1").await.json()["threads"][0].clone();
        assert_eq!(row["question"]["requestId"], json!(id));
        let (choice, poll) = (choose(&id, "A"), format!("/api/agent/claude-wait/{id}"));
        let (reply, end) = tokio::join!(engine.answer("one", &choice), engine.wait_on(&poll));
        assert_eq!((reply, end), (done(), answered("Old?")));
    });
}

/// `phone-approvals.test.mjs` 1144: neither approval nor question answers force a fresh scan.
#[test]
fn an_approval_and_a_question_answer_keep_the_cached_row() {
    run(async {
        let engine = start(json!([claude()])).await;
        let (asked, held) = (engine.open(&ask("claude", "key")).await, engine.open(&tool("claude", "key")).await);
        engine.get("/api/dashboard").await;
        for body in [decide(&held, "allow"), choose(&asked, "A")] {
            let before = engine.loads();
            assert_eq!(engine.answer("one", &body).await, done());
            assert_eq!(engine.loads() - before, 0, "{body}");
        }
    });
}

/// `phone-approvals.test.mjs` 451
#[test]
fn codex_questions_reject_forbidden_other_text_and_return_separate_answer_items() {
    run(async {
        let engine = start(json!([row_of("codex")])).await;
        let question = |label: &str, takes_other: bool| json!({ "question": "Pick a value?", "options": [{ "label": label }], "multiSelect": false, "allowOther": takes_other });
        let id = engine.open(&asks("codex", json!([question("One, two", false), question("Three", true)]))).await;
        let typed = json!({ "selected": [], "other": "Four, five" });
        let bad = json!({ "requestId": id, "answers": [typed, typed] });
        assert_eq!(engine.answer("one", &bad).await, (400, error("Invalid answer.")));
        assert_eq!(engine.wait(&id).await, json!({ "state": "open" }));
        let items = json!([{ "selected": ["One, two"] }, typed]);
        assert_eq!(engine.answer("one", &json!({ "requestId": id, "answers": items })).await, done());
        let wanted = json!({ "state": "answered", "answers": { "Pick a value?": "Four, five" }, "answerItems": items });
        assert_eq!(engine.wait(&id).await, wanted);
    });
}

/// `claude-questions.test.mjs` 604 and 742
#[test]
fn an_agy_answer_goes_into_its_terminal_before_the_request_closes() {
    run(async {
        let engine = start(json!([row_of("antigravity")])).await;
        let cannot = "Cannot answer in agy now. Answer on the PC.";
        let no_form = "agy shows no answer form. Answer or press Esc in the agy window on the PC.";
        let asked = engine.open(&ask("antigravity", "key")).await;
        for (outcome, text) in [("failed", cannot), ("closed", CLOSED), ("no-form", no_form), ("unknown", cannot)] {
            engine.reply_to("typed", outcome.into());
            // The request stays open.
            for _ in 0..2 {
                assert_eq!(engine.answer("one", &choose(&asked, "B")).await, (409, error(text)), "{outcome}");
            }
        }
        let content = json!([[["Synthetic question?", ["A", "B"], false]], [[["B"], null]]]);
        let call = json!(["typed", "one", content, NOW]);
        assert_eq!(engine.fakes.calls.take().into_iter().filter(|got| *got == call).count(), 8);
        engine.reply_to("typed", "done".into());
        engine.fakes.hold("typed");
        let body = choose(&asked, "B");
        let (first, second) = tokio::join!(engine.answer("one", &body), async {
            until("keys", || engine.count_of("typed") == 1).await;
            let second = engine.answer("one", &body).await;
            engine.fakes.release("typed");
            second
        });
        assert_eq!((first, second), (done(), (409, error(cannot))));
        assert_eq!(engine.count_of("typed"), 1);
        assert!(!engine.is_open("antigravity", "key"));
        // An approval counts only while its dialog is on the screen.
        let held = engine.open(&tool("antigravity", "key")).await;
        assert_eq!(engine.answer("one", &decide(&held, "allow")).await, (409, error(CLOSED)));
        engine.requests().set_on_screen(&held, true);
        for (outcome, decision, wanted) in [
            ("closed", "allow", (409, error("This request is closed."))),
            ("failed", "deny", (409, error(cannot))),
            ("done", "allow", done()),
        ] {
            engine.reply_to("typed", outcome.into());
            engine.fakes.calls.take();
            assert_eq!(engine.answer("one", &decide(&held, decision)).await, wanted);
            let content = json!(["Allow Bash?", [["Command", "echo synthetic"]], decision]);
            assert_eq!(engine.calls(), [json!(["typed", "one", content, NOW])]);
        }
        assert_eq!(engine.wait(&held).await["state"], "answered");
    });
}

/// `phone-approvals.test.mjs` 1414
#[test]
fn an_mcode_answer_goes_to_the_kitty_keys_and_an_unknown_outcome_closes_the_request() {
    run(async {
        let engine = start(json!([row_of("mcode")])).await;
        let asked = engine.open(&ask("mcode", "key")).await;
        engine.fakes.calls.take();
        // A newer dialog must not get the answer, so the keys get the time of this request.
        engine.clock.add(5);
        for (outcome, text) in [
            ("failed", "Cannot answer in MiniMax Code now. Answer on the PC."),
            ("closed", CLOSED),
            ("unknown", "ASB typed the answer, but MiniMax Code still shows the request. Answer on the PC."),
        ] {
            assert!(engine.is_open("mcode", "key"));
            engine.reply_to("typed", outcome.into());
            assert_eq!(engine.answer("one", &choose(&asked, "B")).await, (409, error(text)));
        }
        assert!(!engine.is_open("mcode", "key"));
        assert_eq!(engine.answer("one", &choose(&asked, "B")).await, (409, error(CLOSED)));
        let content = json!([[["Synthetic question?", ["A", "B"], false]], [[["B"], null]]]);
        assert_eq!(engine.calls(), vec![json!(["typed", "one", content, NOW]); 3]);
        engine.reply_to("typed", "done".into());
        let held = engine.open(&tool("mcode", "key")).await;
        assert_eq!(engine.answer("one", &decide(&held, "deny")).await, done());
        let content = json!(["Allow Bash?", [["Command", "echo synthetic"]], "deny"]);
        assert_eq!(engine.calls().last().unwrap(), &json!(["typed", "one", content, NOW + 5]));
    });
}

/// `question-text.test.mjs` 175: ASB only shows this question, so there is no request.
#[test]
fn the_answer_route_refuses_a_read_only_question() {
    run(async {
        let mut row = claude();
        row["questionPending"] = true.into();
        row["hidden"]["questionText"] = "Start this in its own session? Synthetic side task".into();
        let engine = start(json!([row])).await;
        assert_eq!(engine.answer("one", &choose(NEXT, "Do it here")).await, (409, error(CLOSED)));
    });
}

/// `next-step-answer.test.mjs` 231
#[test]
fn the_answer_route_runs_the_contract_replies_and_sends_one_frame_with_the_exact_text() {
    run(async {
        let engine = start(json!([next_row()])).await;
        for answers in [
            json!([{ "selected": ["Go on"], "other": "x" }]),
            json!([{ "selected": [] }]),
            json!([{ "selected": ["Not an option"] }]),
            json!([]),
            json!([{ "selected": ["Go on"] }, { "selected": ["Stop here"] }]),
            json!([{ "selected": ["Go on"], "extra": 1 }]),
            json!([{ "other": "x" }]),
            json!([{ "selected": ["Go on"], "other": "x".repeat(4001) }]),
            json!([{ "selected": [], "other": "bell\u{7}" }]),
        ] {
            let answer = engine.answer("one", &json!({ "requestId": NEXT, "answers": answers })).await;
            assert_eq!(answer, (400, error("Invalid answer.")), "{answers}");
        }
        assert_eq!(engine.answer("one", &choose(&"0".repeat(32), "Go on")).await, (409, error(CLOSED)));
        assert_eq!(engine.calls(), NONE);
        assert_eq!(engine.answer("one", &choose(NEXT, "Go on")).await, done());
        let bind = engine.fakes.calls.borrow().iter().find(|call| call[0] == "bind").cloned().unwrap();
        let frame = engine.frames().remove(0);
        // One ID for the binding and the message (266).
        assert_eq!(bind, json!(["bind", "asb:1/made-up/one", frame.message_id, 10_000]));
        assert_eq!(frame.message, json!({ "msgId": frame.message_id, "text": "Go on", "hopChain": [] }));
        assert_eq!(
            frame.sender,
            json!({"machineId":"fedcba9876543210", "sessionId":"759040e7-9201-496c-8ce6-949af99ac498", "name":"user", "agent":"phone", "mode":"unknown"})
        );
        assert_eq!((&frame.sender["name"], &*frame.input), (&json!("user"), "Go on"));
        for _ in 0..2 {
            let again = engine.answer("one", &choose(NEXT, "Stop here")).await;
            assert_eq!(again, (409, error("Already answered.")));
        }
        assert_eq!(engine.frames().len(), 0);
        // The mark stays for 10 minutes.
        engine.clock.add(10 * 60_000);
        let other = json!({ "requestId": NEXT, "answers": [{ "selected": [], "other": "line one\nline two\ttab" }] });
        assert_eq!(engine.answer("one", &other).await, done());
        assert_eq!(engine.frames()[0].input, "line one\nline two\ttab");
    });
}

/// `next-step-answer.test.mjs` 281 and 312
#[test]
fn two_concurrent_answers_give_one_relay_call_and_the_mark_goes_away_only_on_not_sent() {
    run(async {
        let engine = start(json!([next_row()])).await;
        let body = choose(NEXT, "Go on");
        let no_input = "This session cannot take typing from the phone. Send it on the PC. Run the session in kitty or tmux to send from the phone.";
        let cannot = "Cannot send now. Answer on the PC.";
        for (reason, status, text) in [
            ("rate-limited", 429, "Too many answers. Try again in a minute."),
            ("target-unavailable", 409, NOT_LIVE),
            ("target-changed", 409, NOT_LIVE),
            ("native-unavailable", 409, no_input),
            ("binding-expired", 409, cannot),
            ("relay-unavailable", 409, cannot),
        ] {
            engine.reply_to("deliver", json!({ "outcome": "not-sent", "reason": reason }));
            for _ in 0..2 {
                assert_eq!(engine.answer("one", &body).await, (status, error(text)), "{reason}");
            }
        }
        engine.fakes.replies.borrow_mut().clear();
        engine.reply_to("bind", json!({ "ok": false, "code": "not-live" }));
        assert_eq!(engine.answer("one", &body).await, (409, error(NOT_LIVE)));
        engine.fakes.replies.borrow_mut().clear();
        engine.fakes.turn("running", false);
        assert_eq!(engine.answer("one", &body).await, (409, error(NO_RELAY)));
        engine.fakes.turn("running", true);
        engine.fakes.calls.take();
        // The text can be out, so the mark stays.
        engine.reply_to("deliver", json!({ "outcome": "unknown" }));
        engine.fakes.hold("deliver");
        let (first, second) = tokio::join!(engine.answer("one", &body), async {
            until("write", || engine.count_of("deliver") == 1).await;
            let second = engine.answer("one", &body).await;
            engine.fakes.release("deliver");
            second
        });
        assert_eq!((first, second), (done(), (409, error("Already answered."))));
        assert_eq!(engine.answer("one", &body).await, (409, error("Already answered.")));
        assert_eq!(engine.frames().len(), 1);
    });
}

/// `next-step-answer.test.mjs` 173 and 206, the answers
#[test]
fn a_hook_request_or_a_real_question_holds_the_next_step_answer() {
    run(async {
        let engine = start(json!([next_row()])).await;
        engine.open(&ask("claude", "key")).await;
        assert_eq!(engine.answer("one", &choose(NEXT, "Go on")).await, (409, error(CLOSED)));
        let held = (409, error("The session asks another question. Answer that one first."));
        engine.change_board(|board| board["threads"][0]["hidden"]["realQuestion"] = true.into());
        engine.server.invalidate_dashboard("made-up", Invalidation { hard: true, dirty: true });
        assert_eq!(engine.answer("one", &choose(NEXT, "Go on")).await, held);
        engine.requests().close_all(None);
        assert_eq!(engine.answer("one", &choose(NEXT, "Go on")).await, held);
        engine.change_board(|board| board["threads"][0]["hidden"]["realQuestion"] = false.into());
        engine.server.invalidate_dashboard("made-up", Invalidation { hard: true, dirty: true });
        assert_eq!(engine.answer("one", &choose(NEXT, "Go on")).await, done());
        assert_eq!(engine.frames().len(), 1);
    });
}

/// `next-step-answer.test.mjs` 463
#[test]
fn a_member_answer_runs_the_members_own_checks_its_switch_its_inbox_its_relay_and_its_in_flight_list() {
    run(async {
        let mut remote = next_row();
        remote["id"] = MEMBER.into();
        remote["remote"] = true.into();
        let engine = start(json!([next_row(), remote])).await;
        let body = choose(NEXT, "Go on");
        engine.reply_to("bind", json!({ "ok": false, "code": "not-live" }));
        assert_eq!(engine.answer_member("one", &body).await, (409, error(NOT_LIVE)));
        engine.fakes.replies.borrow_mut().clear();
        engine.fakes.turn("running", false);
        assert_eq!(engine.answer_member("one", &body).await, (409, error(NO_RELAY)));
        engine.fakes.turn("running", true);
        engine.fakes.turn("answer", false);
        assert_eq!(engine.answer_member("one", &body).await, (409, error(CLOSED)));
        engine.fakes.turn("answer", true);
        engine.fakes.calls.take();
        let (first, second) = tokio::join!(engine.answer_member("one", &body), engine.answer_member("one", &body));
        assert_eq!((first, second), (done(), (409, error("Already answered."))));
        assert_eq!(engine.frames().len(), 1);
        for id in [MEMBER, "none"] {
            assert_eq!(engine.answer_member(id, &body).await, (409, error(CLOSED)));
        }
        assert_eq!(engine.calls(), NONE);
    });
}

/// `phone-members.test.mjs` 467
#[test]
fn a_board_caller_sees_and_answers_local_and_member_requests_with_phone_switches_off_while_a_phone_keeps_the_switches()
{
    run(async {
        let (question, approve) = ("c".repeat(32), "d".repeat(32));
        let options =
            json!([{ "label": "Lint", "description": "Run Lint." }, { "label": "Test", "description": "Run Test." }]);
        let questions = json!([{ "question": "Which made-up steps?", "header": "Steps", "options": options, "multiSelect": true, "allowOther": true }]);
        let requests = json!([
            { "kind": "question", "requestId": question, "questions": questions, "createdAtMs": NOW },
            { "kind": "approval", "requestId": approve, "approval": approval(), "createdAtMs": NOW },
        ]);
        let member = json!({
            "id": MEMBER, "machineId": "0123456789abcdef", "provider": "claude-desktop-code", "surface": "app", "remote": true,
            "hidden": { "memberRequests": requests },
        });
        let engine = start(json!([member, claude()])).await;
        let local = engine.open(&ask("claude", "key")).await;
        for switch in ["answer", "approve", "message"] {
            engine.fakes.turn(switch, false);
        }
        let phone: Headers<'_> = &[("x-asb-phone-device-id", "phone-1")];
        let rows = async |headers| engine.get_with("/api/dashboard?text=1", headers).await.json()["threads"].clone();
        let board = rows(&[]).await;
        assert_eq!(board[0]["question"]["requestId"], json!(question));
        assert_eq!(board[0]["question"]["questions"], questions);
        assert_eq!(board[0]["approval"]["requestId"], json!(approve));
        assert_eq!(board[0]["approval"]["display"], approval()["display"]);
        let shown = rows(phone).await;
        assert_eq!((&shown[0]["question"], &shown[0]["approval"]), (&Value::Null, &Value::Null));
        engine.calls();
        let answer = json!({ "requestId": question, "answers": [{ "selected": ["Lint", "Test"] }] });
        let allow = decide(&approve, "allow");
        for body in [&answer, &allow] {
            assert_eq!(engine.answer_as(MEMBER, body, phone).await, (409, error(CLOSED)));
        }
        assert_eq!(engine.calls(), NONE);
        for body in [&answer, &allow] {
            assert_eq!(engine.answer(MEMBER, body).await, done());
            assert_eq!(engine.calls(), [json!(["answerMember", MEMBER, js::stringify(body), null])]);
        }
        // This machine checks the body first.
        assert_eq!(engine.answer(MEMBER, &choose(&question, "Deploy")).await, (400, error("Invalid answer.")));
        assert_eq!(engine.calls(), NONE);
        // Phone callers still respect the phone switches on local rows, while the board bypasses them.
        assert_eq!(shown[1]["question"], Value::Null);
        assert_eq!(engine.answer_as("one", &choose(&local, "A"), phone).await, (409, error(CLOSED)));
        assert!(engine.is_open("claude", "key"));
        assert_eq!(board[1]["question"]["requestId"], json!(local));
        assert_eq!(engine.answer("one", &choose(&local, "A")).await, done());
        assert!(!engine.is_open("claude", "key"));
    });
}

/// `phone-files.test.mjs` 663, without the lists of the phones
#[test]
fn device_rights_govern_the_actions_of_a_phone() {
    run(async {
        let mut next = next_row();
        next["id"] = "next".into();
        next["hidden"]["cliSessionIds"] = json!(["other"]);
        let engine = start(json!([claude(), next])).await;
        let (asked, held) = (engine.open(&ask("claude", "key")).await, engine.open(&tool("claude", "key")).await);
        let restricted: Headers<'_> = &[("x-asb-phone-device-id", services::DEVICE)];
        let refused = (403, error("Not for this phone."));
        let (choice, step, decision) = (choose(&asked, "A"), choose(NEXT, "Go on"), decide(&held, "allow"));
        engine.fakes.turn("denied", json!(["answer", "approve"]));
        for (row, body) in [("one", &choice), ("next", &step), ("one", &decision)] {
            assert_eq!(engine.answer_as(row, body, restricted).await, refused);
        }
        engine.fakes.turn("denied", json!(["message"]));
        let pixel = device(services::DEVICE, "Pixel");
        assert_eq!(engine.say_as("one", &hello("a"), &pixel).await.error(), (403, "Not for this phone.".to_owned()));
        let upload = engine.post_with("/api/files", "x", &[restricted[0], ("x-asb-file-name", "a.png")]).await;
        assert_eq!(upload.error(), (403, "Not for this phone.".to_owned()));
        // Another phone has its rights, and a next-step answer needs no right for messages.
        let other = device("b1b2c3d4e5f6", "Pixel");
        assert_eq!(engine.say_as("one", &message("b", "Hello."), &other).await.status, 200);
        for (row, body) in [("next", &step), ("one", &choice), ("one", &decision)] {
            assert_eq!(engine.answer_as(row, body, restricted).await, done());
        }
    });
}

#[test]
fn a_refused_wake_holds_only_the_pending_answer_and_only_a_message_shows_the_reason() {
    run(async {
        let mut row = next_row();
        row["hidden"]["nextStep"]["live"] = false.into();
        row["canMessage"] = false.into();
        let engine = start(json!([row])).await;
        let body = choose(NEXT, "Go on");
        engine.reply_to("bind", json!({"ok":false,"code":"wake-refused","message":"Example."}));
        engine.fakes.hold("bind");
        let (first, second) = tokio::join!(engine.answer("one", &body), async {
            until("binding", || engine.count_of("bind") == 1).await;
            let second = engine.answer("one", &body).await;
            engine.fakes.release("bind");
            second
        });
        assert_eq!(first, (409, error(NOT_LIVE)));
        assert_eq!(second, (409, error("Already answered.")));
        assert_eq!(engine.say("one", &hello("a")).await.error(), (409, "Example.".to_owned()));
        engine.fakes.replies.borrow_mut().clear();
        for number in 0..120 {
            assert_eq!(engine.say("one", &messages::numbered(number)).await.status, 200);
        }
        assert_eq!(engine.say("one", &hello("a")).await.status, 429);
        assert_eq!(engine.answer("one", &body).await, done());
    });
}

/// phone-members.test.mjs 241
#[test]
fn a_member_next_step_identifies_the_device_or_loopback() {
    run(async {
        for (id, expected) in
            [(None, "759040e7-9201-496c-8ce6-949af99ac498"), (Some("phone-1"), "81bbf069-afff-4815-8763-e0eed49d4d0b")]
        {
            let engine = start(json!([next_row()])).await;
            let device = id.map(|id| asb_engine::group::PeerDevice { id: id.to_owned(), name: "Pixel".into() });
            let answer = engine
                .server
                .answer_local_thread("one", Lossless::from(choose(NEXT, "Go on")), device)
                .unwrap()
                .await
                .unwrap();
            assert_eq!(reply(&answer), done());
            assert_eq!(engine.frames()[0].sender["sessionId"], expected);
        }
    });
}

#[test]
fn local_desktop_board_can_message_attach_files_answer_questions_and_approve_with_phone_switches_off() {
    run(async {
        let mut row = claude();
        row["reference"] = "asb:1/made-up/one".into();
        let engine = setup("questions phone relay bind", json!([row])).start().await;
        for switch in ["answer", "approve", "message", "sendText", "paired"] {
            engine.fakes.turn(switch, false);
        }
        let phone: Headers<'_> = &[("x-asb-phone-device-id", "phone-1")];
        let phone_device = device("phone-1", "Pixel");

        // Open both a local question and a local approval even with all phone switches off and no paired phone.
        let asked = engine.open(&ask("claude", "key")).await;
        let held = engine.open(&tool("claude", "key")).await;

        let board_row = engine.get("/api/dashboard?text=1").await.json()["threads"][0].clone();
        assert_eq!(board_row["question"]["requestId"], json!(asked));
        assert_eq!(board_row["approval"]["requestId"], json!(held));
        let phone_row = engine.get_with("/api/dashboard?text=1", phone).await.json()["threads"][0].clone();
        assert_eq!((&phone_row["question"], &phone_row["approval"]), (&Value::Null, &Value::Null));

        // Phone cannot upload, message, answer, or approve while switches are off.
        let phone_upload = engine.post_with("/api/files", "hello", &[phone[0], ("x-asb-file-name", "a.txt")]).await;
        assert_eq!(phone_upload.error(), (404, "Route is not available.".to_owned()));
        assert_eq!(
            engine.say_as("one", &hello("a"), &phone_device).await.error(),
            (404, "Route is not available.".to_owned())
        );
        assert_eq!(engine.answer_as("one", &choose(&asked, "A"), phone).await, (409, error(CLOSED)));
        assert_eq!(engine.answer_as("one", &decide(&held, "allow"), phone).await, (409, error(CLOSED)));

        // Local desktop board uploads a file and sends a message with that attachment.
        let upload = engine.post_with("/api/files", "board attachment", &[("x-asb-file-name", "note.txt")]).await;
        assert_eq!(upload.status, 200, "{upload:?}");
        let file_id = str(&upload.json()["fileId"]).to_owned();
        let mut msg = message("b", "Check this file.");
        msg["files"] = json!([file_id]);
        let sent = engine.say("one", &msg).await;
        assert_eq!((sent.status, sent.json()), (200, json!({ "sent": true })));
        let frame = engine.frames().remove(0);
        assert!(frame.input.contains("Attached file:") && frame.input.ends_with("Check this file."));

        // Local desktop board answers the question and approves the permission request.
        assert_eq!(engine.answer("one", &choose(&asked, "A")).await, done());
        assert_eq!(engine.wait(&asked).await["answers"], json!({ "Synthetic question?": "A" }));
        assert_eq!(engine.answer("one", &decide(&held, "allow")).await, done());
        assert_eq!(engine.wait(&held).await, json!({ "state": "answered", "decision": "allow" }));
    });
}
