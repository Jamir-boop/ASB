//! The tests of the store of phone requests in `test/claude-questions.test.mjs` and `test/phone-approvals.test.mjs`. The hooks, the routes, and the cards are
//! in later parts.

use std::cell::Cell;
use std::collections::HashSet;
use std::future::{pending, ready};

use asb_core::agy::request::Decision;
use asb_core::requests::{
    CODEX_FIRST_MS, PhoneDecision, RequestKind, answers_for, checked_approval, checked_decision, checked_questions,
};
use asb_engine::questions::{RequestAnswer, RequestContent, RequestStore, SOCKET_GRACE, WaitReply};
use tokio::sync::oneshot;

use super::*;

const CLAUDE: &str = "claude";
const QUESTION: RequestKind = RequestKind::Question;
const APPROVAL: RequestKind = RequestKind::Approval;

/// A store whose clock goes with the made-up time of the timers.
struct Phone(RequestStore);

impl std::ops::Deref for Phone {
    type Target = RequestStore;

    fn deref(&self) -> &RequestStore {
        &self.0
    }
}

fn question(extra: Value) -> Value {
    let options = json!([{ "label": "A", "description": "First" }, { "label": "B" }]);
    with(&json!({ "question": "Synthetic question?", "header": "Pick", "options": options }), &extra)
}

fn approval(extra: Value) -> Value {
    let display = json!([{ "label": "Command", "text": "echo synthetic", "mono": true }]);
    with(&json!({ "kind": "tool", "title": "Allow Bash?", "display": display, "note": true }), &extra)
}

fn answer_a() -> RequestAnswer {
    let questions = checked_questions(&Lossless::from(json!([question(json!({}))]))).unwrap();
    RequestAnswer::Answers(answers_for(&questions, &Lossless::from(json!([{ "selected": ["A"] }]))).unwrap())
}

fn decide(decision: Decision) -> RequestAnswer {
    RequestAnswer::Decision(PhoneDecision { decision, note: None })
}

impl Phone {
    fn new() -> Self {
        let start = tokio::time::Instant::now();
        let clock = Arc::new(move || NOW + i64::try_from(start.elapsed().as_millis()).unwrap());
        Self(RequestStore::new(clock, SOCKET_GRACE))
    }

    fn try_ask(&self, provider: &str, session: &str, questions: Value) -> Result<String, HttpError> {
        self.open(provider, session, Some(&Lossless::from(questions)), None)
    }

    fn try_hold(&self, provider: &str, session: &str, approval: Value) -> Result<String, HttpError> {
        self.open(provider, session, None, Some(&Lossless::from(approval)))
    }

    /// Opens a question.
    fn ask(&self, provider: &str, session: &str) -> String {
        self.try_ask(provider, session, json!([question(json!({}))])).unwrap()
    }

    /// Opens an approval.
    fn hold(&self, provider: &str, session: &str) -> String {
        self.try_hold(provider, session, approval(json!({}))).unwrap()
    }

    /// The reply of a wait that the client holds for `max_ms`.
    async fn poll(&self, id: &str, max_ms: i64) -> Option<WaitReply> {
        Some(self.wait(id, max_ms, pending())?.await)
    }

    async fn state(&self, id: &str) -> Option<&'static str> {
        Some(match self.poll(id, 0).await? {
            WaitReply::Open => "open",
            WaitReply::Closed => "closed",
            WaitReply::Answered(_) => "answered",
        })
    }

    fn shown(&self, provider: &str, session: &str, kind: Option<RequestKind>) -> Option<String> {
        self.for_session(provider, session, kind).map(|request| request.request_id.clone())
    }

    fn of(&self, session: &str) -> Option<String> {
        self.shown(CLAUDE, session, None)
    }

    fn see(&self, provider: &str, kind: RequestKind, sessions: &[&str]) {
        self.reconcile(provider, kind, &sessions.iter().copied().collect(), &HashSet::new());
    }
}

/// `{ statusCode, message }`
fn refused(result: Result<String, HttpError>) -> (u16, String) {
    let error = result.unwrap_err();
    (error.status_code, error.message)
}

#[test]
fn the_store_checks_each_limit_of_a_question() {
    run(async {
        let store = Phone::new();
        let long = |text: &str, count: usize| text.repeat(count);
        let one = |extra: Value| json!([question(extra)]);
        let options =
            |count: usize| -> Value { (0..count).map(|index| json!({ "label": format!("L{index}") })).collect() };
        let many = |count: usize| Value::Array(vec![question(json!({})); count]);
        let good = [
            many(1),
            many(4),
            one(json!({ "question": long("q", 2000) })),
            one(json!({ "question": "Line one\nline two" })),
            one(json!({ "question": "Tab\there" })),
            one(json!({ "header": long("h", 100) })),
            one(json!({ "header": "" })),
            one(json!({ "options": options(8) })),
            one(json!({ "options": [{ "label": long("l", 200) }] })),
            one(json!({ "options": [{ "label": "A", "description": long("d", 1000) }] })),
            one(json!({ "options": [{ "label": "A", "description": "Two\nlines" }] })),
            one(json!({ "options": [{ "label": "A", "description": "Tab\there" }] })),
            one(json!({ "multiSelect": true })),
            one(json!({ "allowOther": false })),
        ];
        for (index, questions) in good.into_iter().enumerate() {
            let id = store.try_ask(CLAUDE, &format!("s-{index}"), questions).unwrap();
            assert!(id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()), "{index}");
        }
        let bad = [
            many(0),
            many(5),
            json!("x"),
            one(json!({ "question": long("q", 2001) })),
            one(json!({ "question": "" })),
            one(json!({ "question": "Bell\u{7}" })),
            one(json!({ "header": long("h", 101) })),
            one(json!({ "header": "Line\nbreak" })),
            one(json!({ "header": "Tab\there" })),
            one(json!({ "options": options(9) })),
            one(json!({ "options": [] })),
            one(json!({ "options": [{ "label": long("l", 201) }] })),
            one(json!({ "options": [{ "label": "" }] })),
            one(json!({ "options": [{ "label": "A" }, { "label": "A" }] })),
            one(json!({ "options": [{ "label": "Line\nbreak" }] })),
            one(json!({ "options": [{ "label": "Tab\there" }] })),
            one(json!({ "options": [{ "label": "A", "description": long("d", 1001) }] })),
            one(json!({ "options": [{ "label": "A", "description": "Bell\u{7}" }] })),
            one(json!({ "multiSelect": "yes" })),
            one(json!({ "allowOther": "no" })),
        ];
        for (index, questions) in bad.into_iter().enumerate() {
            let result = store.try_ask(CLAUDE, "bad", questions);
            assert_eq!(refused(result), (400, "Invalid question.".to_owned()), "{index}");
        }
        // Only the known keys, and multiSelect false when missing.
        let extra = one(json!({ "extra": "x", "options": [{ "label": "A", "other": 1 }] }));
        let id = store.try_ask(CLAUDE, "copy", extra).unwrap();
        let request = store.for_session(CLAUDE, "copy", None).unwrap();
        assert_eq!(request.request_id, id);
        let RequestContent::Questions(questions) = &request.content else { panic!("no question") };
        assert_eq!(
            questions[0].to_json().to_value(),
            json!({ "question": "Synthetic question?", "header": "Pick", "options": [{ "label": "A" }],
                "multiSelect": false })
        );
    });
}

#[test]
fn the_store_keeps_one_open_request_per_session_and_at_most_32() {
    run(async {
        let store = Phone::new();
        let first = store.ask(CLAUDE, "s1");
        let second = store.ask(CLAUDE, "s1");
        assert_eq!(store.of("s1"), Some(second.clone()));
        assert_eq!(store.open_requests().len(), 1);
        assert_ne!(first, second);
        for index in 2..=32 {
            store.ask(CLAUDE, &format!("s{index}"));
        }
        let result = store.try_ask(CLAUDE, "s33", json!([question(json!({}))]));
        assert_eq!(refused(result), (503, "Too many open questions.".to_owned()));
        // A new request of a session with an open one replaces it, also at the limit.
        store.ask(CLAUDE, "s5");
    });
}

#[test]
fn wait_settles_at_once_on_an_answer_and_a_close_and_after_its_time_with_open() {
    run(async {
        let store = Phone::new();
        let id = store.ask(CLAUDE, "s1");
        let started = tokio::time::Instant::now();
        assert_eq!(store.poll(&id, 30).await, Some(WaitReply::Open));
        assert!(started.elapsed() >= Duration::from_millis(30));
        let held = store.wait(&id, 20_000, pending()).unwrap();
        assert!(store.answer(&id, answer_a()));
        let reply = held.await;
        assert_eq!(
            reply.to_json().to_value(),
            json!({ "state": "answered", "answers": { "Synthetic question?": "A" }, "answerItems": [{ "selected": ["A"] }] })
        );
        assert_eq!(store.poll(&id, 20_000).await, Some(reply));
        assert!(!store.answer(&id, answer_a()));
        let other = store.ask(CLAUDE, "s2");
        let closing = store.wait(&other, 20_000, pending()).unwrap();
        store.close(&other);
        assert_eq!(closing.await, WaitReply::Closed);
        assert!(!store.answer(&other, answer_a()));
        assert!(store.wait(&"0".repeat(32), 10, pending()).is_none());
        // A client that goes away ends a held wait.
        let third = store.ask(CLAUDE, "s3");
        let (left, gone) = oneshot::channel::<()>();
        let aborted = store.wait(&third, 20_000, async move { drop(gone.await) }).unwrap();
        drop(left);
        assert_eq!(aborted.await, WaitReply::Open);
        store.close_all(None);
        assert!(store.open_requests().is_empty());
    });
}

#[test]
fn reconcile_sweep_and_the_drop_follow_their_times() {
    run(async {
        let store = Phone::new();
        let seen = store.ask(CLAUDE, "seen");
        let unseen = store.ask(CLAUDE, "unseen");
        store.see(CLAUDE, QUESTION, &["seen"]);
        sleep_ms(10_000).await;
        store.see(CLAUDE, QUESTION, &[]);
        // Seen, then gone: closed. Never seen within 30 s: stays.
        assert_eq!(store.of("seen"), None);
        assert_eq!(store.of("unseen"), Some(unseen.clone()));
        sleep_ms(20_001).await;
        store.see(CLAUDE, QUESTION, &[]);
        assert_eq!(store.of("unseen"), None);
        // A closed request answers a late poll for 60 s, then it is gone.
        assert_eq!(store.state(&seen).await, Some("closed"));
        sleep_ms(39_998).await;
        assert_eq!([store.state(&seen).await, store.state(&unseen).await], [Some("closed"), Some("closed")]);
        sleep_ms(1).await;
        assert_eq!([store.state(&seen).await, store.state(&unseen).await], [None, Some("closed")]);
        sleep_ms(20_000).await;
        assert_eq!(store.state(&unseen).await, Some("closed"));
        sleep_ms(1).await;
        assert_eq!(store.state(&unseen).await, None);
        assert!(!store.has_requests());
        // Sweep: no wait for more than 60 s closes.
        let swept = store.ask(CLAUDE, "swept");
        sleep_ms(60_000).await;
        store.sweep();
        assert_eq!(store.of("swept"), Some(swept.clone()));
        store.poll(&swept, 0).await;
        sleep_ms(60_001).await;
        store.sweep();
        assert_eq!(store.of("swept"), None);
        // An answered request is dropped 60 s after its answer.
        let answered = store.ask(CLAUDE, "answered");
        store.answer(&answered, answer_a());
        sleep_ms(60_000).await;
        assert_eq!(store.state(&answered).await, None);
    });
}

#[test]
fn a_question_text_that_is_an_object_key_name_keeps_its_answer() {
    let questions = json!([{ "question": "__proto__", "options": [{ "label": "A" }], "multiSelect": false }]);
    let questions = checked_questions(&Lossless::from(questions)).unwrap();
    let answers = answers_for(&questions, &Lossless::from(json!([{ "selected": ["A"] }]))).unwrap();
    assert_eq!(answers.to_json().to_value()["answers"], json!({ "__proto__": "A" }));
}

#[test]
fn antigravity_question_requests_survive_a_sweep_and_close_by_reconcile() {
    run(async {
        let store = Phone::new();
        let id = store.ask("antigravity", ID);
        // It survives a sweep well past the wait gap.
        sleep_ms(120_000).await;
        store.sweep();
        assert_eq!(store.shown("antigravity", ID, None), Some(id.clone()));
        // Seen pending, then not: it closes.
        store.see("antigravity", QUESTION, &[ID]);
        assert_eq!(store.shown("antigravity", ID, None), Some(id));
        store.see("antigravity", QUESTION, &[]);
        assert_eq!(store.shown("antigravity", ID, None), None);
    });
}

#[test]
fn antigravity_approval_requests_stay_hidden_until_their_dialog_is_on_the_screen() {
    run(async {
        let store = Phone::new();
        let id = store.hold("antigravity", ID);
        assert_eq!(store.shown("antigravity", ID, None), None);
        sleep_ms(120_000).await;
        store.sweep();
        assert!(store.open_requests().iter().any(|request| request.request_id == id));
        assert_eq!(store.shown("antigravity", ID, None), None);
        assert!(store.set_on_screen(&id, true));
        assert!(!store.set_on_screen(&id, true));
        assert_eq!(store.shown("antigravity", ID, None), Some(id));
    });
}

#[test]
fn always_allow_is_restricted_to_agents_and_requests_that_offer_it() {
    run(async {
        let store = Phone::new();
        let always = || approval(json!({ "note": false, "allowAlwaysLabel": "Always allow" }));
        for provider in [CLAUDE, "mcode", "codex"] {
            let result = store.try_hold(provider, "always", always());
            assert_eq!(refused(result), (400, "Invalid approval.".to_owned()), "{provider}");
        }
        let decide_always = |approval: Value| {
            let approval = checked_approval(&Lossless::from(approval)).unwrap();
            checked_decision(&approval, &Lossless::from(json!({ "decision": "allow_always" })))
        };
        let decision = decide_always(always()).unwrap();
        for provider in ["opencode", "antigravity"] {
            let id = store.try_hold(provider, "always", always()).unwrap();
            assert!(store.answer(&id, RequestAnswer::Decision(decision.clone())), "{provider}");
        }
        store.hold("antigravity", "once");
        assert!(decide_always(approval(json!({}))).is_none());
    });
}

fn line(label: &str, text: String, is_mono: bool) -> Value {
    json!({ "label": label, "text": text, "mono": is_mono })
}

fn refuses(store: &Phone, approval: Value) {
    let text = approval.to_string();
    let result = store.try_hold(CLAUDE, "bad", approval);
    assert_eq!(refused(result), (400, "Invalid approval.".to_owned()), "{}", &text[..text.len().min(200)]);
}

/// Opens each of these approvals in a session of its own.
fn takes(store: &Phone, approvals: Vec<Value>) {
    for (index, approval) in approvals.into_iter().enumerate() {
        store.try_hold(CLAUDE, &format!("s-{index}"), approval).unwrap();
    }
}

#[test]
fn the_store_checks_an_approval() {
    run(async {
        let store = Phone::new();
        let display = |lines: Vec<Value>| approval(json!({ "display": lines }));
        let x = |count: usize| "x".repeat(count);
        takes(
            &store,
            vec![
                approval(json!({})),
                approval(json!({ "kind": "plan", "note": false, "display": [] })),
                approval(json!({ "title": "t".repeat(300) })),
                display(vec![line("L", x(1000), false); 8]),
                display(vec![line(&"l".repeat(40), x(4000), true)]),
                display(vec![line("L", "a\tb\nc".to_owned(), true)]),
            ],
        );
        let extra_line = with(&line("L", String::new(), true), &json!({ "extra": 1 }));
        let bad = [
            approval(json!({ "title": "t".repeat(301) })),
            approval(json!({ "title": "" })),
            approval(json!({ "title": "a\nb" })),
            approval(json!({ "kind": "other" })),
            approval(json!({ "note": "yes" })),
            approval(json!({ "extra": 1 })),
            json!("x"),
            display(vec![line("L", String::new(), false); 9]),
            display(vec![line("L", x(3000), false); 3]),
            display(vec![line(&"l".repeat(41), String::new(), true)]),
            display(vec![line("", String::new(), true)]),
            display(vec![line("L", x(4001), true)]),
            display(vec![line("L", "a\u{1b}".to_owned(), true)]),
            display(vec![line("L\t", String::new(), true)]),
            display(vec![json!({ "label": "L", "text": "", "mono": 1 })]),
            display(vec![extra_line]),
            approval(json!({ "allowLabel": "Always allow matching actions" })),
        ];
        for approval in bad {
            refuses(&store, approval);
        }
        // Only mcode can name its allow button: a string of 1 to 64 printable characters.
        let named = |label: Value| store.try_hold("mcode", "m", approval(json!({ "allowLabel": label })));
        for label in ["A", &"l".repeat(64), "Always allow matching actions"] {
            named(json!(label)).unwrap();
        }
        let labels = [
            json!(""),
            json!("l".repeat(65)),
            json!("Tab\there"),
            json!("Line\nbreak"),
            json!(" Allow"),
            json!(7),
            json!(null),
            json!(true),
        ];
        for label in labels {
            assert_eq!(refused(named(label.clone())), (400, "Invalid approval.".to_owned()), "{label}");
        }
        let valid = Lossless::from(approval(json!({})));
        assert_eq!(refused(store.open(CLAUDE, "x", Some(&Lossless::from(json!([]))), Some(&valid))).0, 400);
        assert_eq!(refused(store.open("other", "x", None, Some(&valid))).0, 400);
        assert_eq!(refused(store.open(CLAUDE, "", None, Some(&valid))).0, 400);
    });
}

#[test]
fn the_store_keeps_one_open_request_per_session_and_kind_and_replaces_only_that_one() {
    run(async {
        let store = Phone::new();
        // The same key of another provider is another session.
        let question = store.ask(CLAUDE, "s");
        let asked = store.hold(CLAUDE, "s");
        store.hold("codex", "s");
        let shown = |kind: RequestKind| store.shown(CLAUDE, "s", Some(kind)).unwrap();
        assert_eq!([shown(APPROVAL), shown(QUESTION)], [asked.clone(), question.clone()]);
        let request = store.for_session(CLAUDE, "s", Some(APPROVAL)).unwrap();
        let RequestContent::Approval(content) = &request.content else { panic!("no approval") };
        assert_eq!(content.to_json().to_value(), approval(json!({})));
        assert_eq!(store.open_requests().len(), 3);
        // A newer request replaces only the open one of its own kind, and the store keeps the mark for the answer route.
        let newer = store.try_hold(CLAUDE, "s", approval(json!({ "title": "Allow Edit?" }))).unwrap();
        assert_eq!([shown(APPROVAL), shown(QUESTION)], [newer.clone(), question.clone()]);
        assert_eq!([&asked, &question, &newer].map(|id| store.was_replaced(id)), [true, false, false]);
        assert!(!store.answer(&asked, decide(Decision::Allow)));
        assert_eq!(store.open_requests().len(), 3);
        // The limit counts both kinds together.
        for index in 0..14 {
            store.ask(CLAUDE, &format!("q{index}"));
        }
        for index in 0..15 {
            store.hold("opencode", &format!("a{index}"));
        }
        assert_eq!(store.open_requests().len(), 32);
        assert_eq!(refused(store.try_hold("antigravity", "z", approval(json!({})))).0, 503);
        // At the limit, only a request that replaces one of its own kind opens.
        assert_eq!(refused(store.try_hold(CLAUDE, "q0", approval(json!({})))).0, 503);
        assert!(!store.can_open(CLAUDE, "q0"));
        assert!(store.can_open("opencode", "a0"));
        store.ask(CLAUDE, "q0");
        // It closes only that kind.
        store.close_all(Some(APPROVAL));
        assert!(store.open_requests().iter().all(|request| request.kind() == QUESTION));
        assert!(!store.open_requests().is_empty());
        store.close_all(None);
        assert!(store.open_requests().is_empty());
    });
}

#[test]
fn an_approval_answer_gives_the_decision_to_its_wait_and_reconcile_closes_it_by_its_own_set() {
    run(async {
        let store = Phone::new();
        let allow = store.hold(CLAUDE, "s1");
        let held = store.wait(&allow, 20_000, pending()).unwrap();
        assert!(store.answer(&allow, decide(Decision::Allow)));
        assert_eq!(held.await.to_json().to_value(), json!({ "state": "answered", "decision": "allow" }));
        let deny = store.hold(CLAUDE, "s1");
        let content = checked_approval(&Lossless::from(approval(json!({})))).unwrap();
        let body = json!({ "decision": "deny", "note": "Synthetic note" });
        store.answer(&deny, RequestAnswer::Decision(checked_decision(&content, &Lossless::from(body)).unwrap()));
        assert_eq!(
            store.poll(&deny, 0).await.unwrap().to_json().to_value(),
            json!({ "state": "answered", "decision": "deny", "note": "Synthetic note" })
        );
        // The question set does not close an approval, nor the other way round.
        let seen = store.hold(CLAUDE, "seen");
        let unseen = store.hold(CLAUDE, "unseen");
        let question = store.ask(CLAUDE, "question");
        let opencode = store.hold("opencode", "seen");
        store.see(CLAUDE, APPROVAL, &["seen"]);
        store.see(CLAUDE, QUESTION, &["question"]);
        sleep_ms(10_000).await;
        store.see(CLAUDE, APPROVAL, &["question"]);
        assert_eq!(store.state(&seen).await, Some("closed"));
        assert_eq!(store.of("unseen"), Some(unseen));
        assert_eq!(store.of("question"), Some(question.clone()));
        sleep_ms(20_001).await;
        store.see(CLAUDE, APPROVAL, &[]);
        assert_eq!(store.of("unseen"), None);
        assert_eq!(store.of("question"), Some(question));
        // A provider with no set keeps its request (only the other rules close it).
        assert_eq!(store.shown("opencode", "seen", None), Some(opencode));
        sleep_ms(60_001).await;
        store.sweep();
        assert_eq!(store.shown("opencode", "seen", None), None);
    });
}

/// Also "a held wait whose client is gone closes its record after the socket grace".
#[test]
fn the_socket_rule_closes_a_request_whose_client_left_and_keeps_one_that_polls_again_in_time() {
    run(async {
        for kind in [QUESTION, APPROVAL] {
            let store = Phone::new();
            let id = if kind == QUESTION { store.ask(CLAUDE, "s") } else { store.hold(CLAUDE, "s") };
            let poll = store.wait(&id, 20_000, ready(())).unwrap();
            assert_eq!(poll.await, WaitReply::Open);
            sleep_ms(4_000).await;
            // A new poll inside the grace keeps it.
            let kept = store.wait(&id, 20_000, pending()).unwrap();
            sleep_ms(6_000).await;
            assert_eq!(store.of("s"), Some(id.clone()));
            // The caller drops the wait when its client closed the socket.
            drop(kept);
            sleep_ms(4_999).await;
            assert_eq!(store.of("s"), Some(id.clone()));
            sleep_ms(2).await;
            assert_eq!(store.of("s"), None);
            assert_eq!(store.state(&id).await, Some("closed"));
        }
    });
}

#[test]
fn codex_expires_in_28_s_on_answer_poll_and_list_reads_without_waiting_for_a_sweep() {
    run(async {
        assert_eq!(CODEX_FIRST_MS, 28_000);
        // The clock runs apart from the timers, so a read comes before the timer.
        let clock = TestClock::at(NOW);
        let store = Phone(RequestStore::new(clock.clock(), SOCKET_GRACE));
        let wait = |ms: i64| clock.set(clock.now() + ms);
        let answered = store.hold("codex", "s");
        wait(27_900);
        assert!(store.answer(&answered, decide(Decision::Allow)));
        assert_eq!(store.state(&answered).await, Some("answered"));
        // No list read or sweep before the late answer, poll, or list read.
        let late = store.hold("codex", "s");
        wait(28_100);
        assert!(!store.answer(&late, decide(Decision::Allow)));
        assert_eq!(store.state(&late).await, Some("closed"));
        let polled = store.hold("codex", "s");
        wait(28_100);
        assert_eq!(store.state(&polled).await, Some("closed"));
        let listed = store.hold("codex", "s");
        wait(28_100);
        assert!(store.open_requests().is_empty());
        assert_eq!(store.state(&listed).await, Some("closed"));
        // The timer ends a held wait.
        let store = Phone::new();
        let id = store.hold("codex", "s");
        sleep_ms(27_900).await;
        let held = store.wait(&id, 25_000, pending()).unwrap();
        sleep_ms(101).await;
        assert_eq!(held.await, WaitReply::Closed);
        let other = store.hold("opencode", "s");
        sleep_ms(28_100).await;
        assert!(store.answer(&other, decide(Decision::Allow)));
    });
}

#[test]
fn a_codex_question_closes_at_the_sweep_after_60_s_without_a_poll() {
    run(async {
        let store = Phone::new();
        let id = store.ask("codex", "s");
        sleep_ms(50_000).await;
        assert_eq!(store.state(&id).await, Some("open"));
        sleep_ms(60_000).await;
        store.sweep();
        assert_eq!(store.shown("codex", "s", None), Some(id.clone()));
        sleep_ms(1).await;
        store.sweep();
        assert_eq!(store.state(&id).await, Some("closed"));
    });
}

#[test]
fn codex_alone_sends_one_change_per_open_answer_and_close() {
    run(async {
        let store = Phone::new();
        let count: Rc<Cell<u32>> = Rc::default();
        let changes = count.clone();
        let subscription = store.on_change(move || changes.set(changes.get() + 1));
        let id = store.hold("codex", "s");
        assert_eq!(count.get(), 1);
        store.answer(&id, decide(Decision::Allow));
        assert_eq!(count.get(), 2);
        for end in ["close", "deadline", "gone"] {
            count.set(0);
            let id = store.hold("codex", "s");
            assert_eq!(count.get(), 1, "{end}");
            match end {
                "close" => {
                    store.close(&id);
                    store.close(&id);
                }
                "deadline" => sleep_ms(28_100).await,
                _ => {
                    assert_eq!(store.wait(&id, 25_000, ready(())).unwrap().await, WaitReply::Open);
                    sleep_ms(5_001).await;
                }
            }
            assert_eq!(count.get(), 2, "{end}");
            assert_eq!(store.state(&id).await, Some("closed"), "{end}");
        }
        count.set(0);
        for provider in [CLAUDE, "opencode", "antigravity"] {
            let id = store.hold(provider, "s");
            store.close(&id);
        }
        assert_eq!(count.get(), 0);
        drop(subscription);
        store.hold("codex", "s");
        assert_eq!(count.get(), 0);
    });
}

#[test]
fn the_open_check_uses_the_capacity_without_opening_or_replacing_a_request() {
    run(async {
        let store = Phone::new();
        assert!(store.can_open("opencode", "ses_new"));
        assert!(!store.has_requests());
        let existing = store.hold("opencode", "ses_0");
        for index in 1..32 {
            store.hold("opencode", &format!("ses_{index}"));
        }
        assert!(!store.can_open("opencode", "ses_new"));
        assert!(store.can_open("opencode", "ses_0"));
        assert_eq!(store.shown("opencode", "ses_0", None), Some(existing));
    });
}

#[test]
fn an_opencode_approval_stays_open_while_its_bridge_counts_the_request_and_closes_after_the_grace_when_it_does_not() {
    run(async {
        let store = Phone::new();
        let first = store.hold("opencode", "ses");
        store.see("opencode", APPROVAL, &["ses"]);
        sleep_ms(31_000).await;
        store.see("opencode", APPROVAL, &["ses"]);
        assert_eq!(store.shown("opencode", "ses", None), Some(first.clone()));
        // The Bridge no longer counts it (a PC answer, or the turn ended): the next load closes it.
        store.see("opencode", APPROVAL, &[]);
        assert_eq!(store.state(&first).await, Some("closed"));
        // A request that the Bridge never counts stays for the grace, then closes; the Claude sets do not close it.
        let second = store.hold("opencode", "ses");
        sleep_ms(29_000).await;
        store.see("opencode", APPROVAL, &[]);
        assert_eq!(store.shown("opencode", "ses", None), Some(second.clone()));
        sleep_ms(2_000).await;
        store.see(CLAUDE, APPROVAL, &[]);
        assert_eq!(store.shown("opencode", "ses", None), Some(second.clone()));
        store.see("opencode", APPROVAL, &[]);
        assert_eq!(store.state(&second).await, Some("closed"));
    });
}

/// The store half of three tests: a question wait hides the permission dialog of its session, so it neither keeps nor closes the approval. Then only the
/// socket rule or the wait gap closes it.
#[test]
fn a_question_wait_neither_keeps_nor_closes_an_approval_of_its_session() {
    run(async {
        let store = Phone::new();
        let load = || {
            store.see(CLAUDE, QUESTION, &["s"]);
            store.reconcile(CLAUDE, APPROVAL, &HashSet::new(), &HashSet::from(["s"]));
        };
        let question = store.ask(CLAUDE, "s");
        let held = store.hold(CLAUDE, "s");
        let shown = |kind: RequestKind| store.shown(CLAUDE, "s", Some(kind));
        sleep_ms(31_000).await;
        load();
        assert_eq!([shown(APPROVAL), shown(QUESTION)], [Some(held.clone()), Some(question.clone())]);
        // The hook that Claude stops drops its wait, and no next poll comes.
        store.wait(&held, 25_000, ready(())).unwrap().await;
        sleep_ms(5_001).await;
        assert_eq!([shown(APPROVAL), shown(QUESTION)], [None, Some(question)]);
        // With no such end, the wait gap closes it after 60 s.
        let last = store.hold(CLAUDE, "s");
        assert_eq!(store.poll(&last, 50).await, Some(WaitReply::Open));
        sleep_ms(59_950).await;
        load();
        store.sweep();
        assert_eq!(shown(APPROVAL), Some(last));
        sleep_ms(1).await;
        store.sweep();
        assert_eq!(shown(APPROVAL), None);
    });
}

#[test]
fn the_store_takes_one_plan_text_of_up_to_16_000_characters_in_a_plan_request_and_keeps_the_tool_limits() {
    run(async {
        let store = Phone::new();
        let plan = |length: usize, more: Vec<Value>| {
            let display = [vec![line("Plan", "p".repeat(length), false)], more].concat();
            approval(json!({ "kind": "plan", "title": "Approve this plan?", "display": display }))
        };
        let tool = |lines: Vec<Value>| approval(json!({ "display": lines }));
        let text = |length: usize, label: &str| line(label, "x".repeat(length), false);
        // 16,500 together; the other texts keep 4,000 each, and only one Plan text is long.
        takes(
            &store,
            vec![
                plan(16_000, vec![text(100, "After")]),
                plan(16_000, vec![text(500, "L")]),
                tool(vec![text(4_000, "Plan")]),
                tool(vec![text(4_000, "A"), text(4_000, "B")]),
            ],
        );
        let control = json!({ "kind": "plan", "display": [line("Plan", "p\u{1b}".to_owned(), false)] });
        let bad = [
            plan(16_001, vec![]),
            plan(16_000, vec![text(501, "L")]),
            plan(12_000, vec![text(4_001, "L")]),
            plan(8_000, vec![text(8_000, "Plan")]),
            approval(control),
            tool(vec![text(4_001, "Plan")]),
            tool(vec![text(4_000, "A"), text(4_000, "B"), text(1, "C")]),
        ];
        for approval in bad {
            refuses(&store, approval);
        }
        // An item that is no object is refused.
        for item in [json!(null), json!("Plan"), json!(["Plan"]), json!(1)] {
            refuses(&store, approval(json!({ "kind": "plan", "display": [item] })));
            refuses(&store, plan(1, vec![item]));
        }
    });
}
