//! The open requests of the agents with the scans of the whole switchboard (`claude-questions.test.mjs` and `phone-approvals.test.mjs`).

use std::sync::Mutex;

use asb_core::activity::messages::Machine;
use asb_core::agy::records::{AgyRecord, agy_record};
use asb_core::agy::rows::{AgyRowState, ScreenState, agy_thread};
use asb_core::agy::screen::AGY_NO_FORM;
use asb_core::requests::RequestKind;
use asb_engine::sounds::{InputChange, Sound};

use super::world::{Rows, find, route, with_phone};
use super::*;
use crate::part_group::id;
use crate::part_group::machine_peers::board_of_threads;
use crate::part_marks::{ID, codex_event, jsonl};
use crate::part_rows::stores::{CODEX_TABLE, codex_row};

const AGY: &str = "9d482c79-a221-41ba-96c9-1c571ac0565b";
const SESSION: &str = "33333333-3333-4333-8333-333333333333";
const CLI_ROW: &str = "cli:33333333-3333-4333-8333-333333333333";
const QUESTION: RequestKind = RequestKind::Question;
const APPROVAL: RequestKind = RequestKind::Approval;
const CLOSED: &str = "This question is closed.";

fn approval() -> Value {
    json!({ "kind": "tool", "title": "Allow Bash?", "display": [{ "label": "Command", "text": "echo synthetic", "mono": true }], "note": true })
}

impl World {
    /// One Claude Code CLI session with a transcript, and the real readers.
    async fn with_cli_session(status: Option<Value>) -> Self {
        Self::with_cli_session_and(status, |_| {}).await
    }

    async fn with_cli_session_and(status: Option<Value>, change: impl FnOnce(&mut SwitchboardOptions)) -> Self {
        let (home, clock) = (Home::new(), TestClock::new());
        let first = json!({ "type": "user", "timestamp": "2026-10-07T13:59:00.000Z", "sessionId": SESSION, "cwd": "/work/synthetic",
            "entrypoint": "cli", "message": { "role": "user", "content": "Synthetic task" } });
        home.put(
            &format!("<home>/.claude/projects/synthetic-project/{SESSION}.jsonl"),
            &format!("{first}\n"),
            NOW,
            0o600,
        );
        home.folder("<home>/.claude/sessions", 0o700);
        let world = Self::of(home, clock, Rows::default(), |home, options| {
            with_phone(home, options);
            change(options);
        })
        .await;
        if let Some(status) = status {
            world.registry(&status);
        }
        world
    }

    /// The record of the session in the registry of its profile.
    fn registry(&self, status: &Value) {
        let mut fields = json!({ "sessionId": SESSION, "name": "synthetic", "cwd": "/work/synthetic", "entrypoint": "cli",
            "kind": "interactive", "startedAt": NOW - 120_000, "statusUpdatedAt": self.clock.now() });
        fields.as_object_mut().unwrap().extend(status.as_object().unwrap().clone());
        self.home.record(0, "<home>/.claude", &fields, self.clock.now());
    }

    /// The session asks a question 30 s ago, and shows it now.
    fn ask_in_transcript(&self) {
        self.ask_at(NOW - 30_000);
    }

    fn ask_at(&self, at_ms: i64) {
        let ask = json!({ "type": "tool_use", "id": "ask-1", "name": "AskUserQuestion",
            "input": { "questions": [{ "question": "Pending marker", "options": [{ "label": "X" }] }] } });
        let line = json!({ "type": "assistant", "timestamp": js::to_iso_string(at_ms as f64).unwrap(),
            "message": { "role": "assistant", "stop_reason": "tool_use", "content": [ask] } });
        self.home.append(
            &format!("<home>/.claude/projects/synthetic-project/{SESSION}.jsonl"),
            &format!("{line}\n"),
            NOW,
        );
    }

    /// The ID of a request that opens.
    async fn hold(&self, provider: &str, session: &str, name: &str, content: Value) -> String {
        let body = json!({ "provider": provider, "sessionKey": session, name: content });
        let (status, reply) = self.post("/api/agent/wait", &body).await;
        assert_eq!((status, &reply["wait"]), (200, &json!(true)), "{reply}");
        reply["requestId"].as_str().unwrap().to_owned()
    }

    fn open_id(&self, provider: &str, session: &str, kind: RequestKind) -> Option<String> {
        self.requests.for_session(provider, session, Some(kind)).map(|request| request.request_id.clone())
    }

    async fn reply_of(&self, request: &str) -> Value {
        self.requests.wait(request, 0, std::future::pending()).unwrap().await.to_json().to_value()
    }

    /// The row of the session in the list for a phone.
    async fn phone_row(&self) -> Value {
        find(&self.scan_with("&text=1").await, CLI_ROW)
    }
}

fn question_wait() -> Value {
    json!({ "status": "waiting", "waitingFor": "input needed" })
}

/// `claude-questions.test.mjs` 742
#[test]
fn antigravity_approval_records_stay_hidden_until_on_screen_show_waiting_on_the_row_and_route_decisions() {
    const COMMAND: &str = "Requesting permission for:\n   touch a.txt\nRun this command?\n> 1. Yes, run command\n  \
                           2. Yes, and always allow\n  3. Yes, persist\n  4. No, cancel\n  ↑/↓ Navigate";
    run(async {
        let (home, clock) = (Home::new(), TestClock::new());
        // What the window of agy shows before a key and after it, and the keys that came.
        let screens = Arc::new(Mutex::new((COMMAND.to_owned(), COMMAND.to_owned())));
        let keys: Arc<Mutex<Vec<String>>> = Arc::default();
        let (shown, typed) = (screens.clone(), keys.clone());
        let [agy_pid, kitty_pid] = [0, 1].map(|index: usize| home.holders[index].child.id());
        let at_ms = NOW + 120_000;
        home.process(agy_pid, "agy", kitty_pid);
        home.process(kitty_pid, "kitty", 1);
        let record = json!({ "conversationId": AGY, "workspace": home.path(), "state": "working", "stateAtMs": at_ms,
            "createdAtMs": at_ms - 1000, "agyPid": agy_pid, "agyStartTicks": home.holders[0].start,
            "kittyWindowId": "2", "kittyPid": kitty_pid.to_string(), "kittyListenOn": format!("unix:@kitty-{kitty_pid}") });
        home.put(&format!("<home>/.local/state/asb/agy/{AGY}.json"), &record.to_string(), NOW, 0o600);
        let world = World::of(home, clock, Rows::default(), |home, options| {
            with_phone(home, options);
            options.kitty_tools.exec = Box::new(move |args, input| {
                if args.contains(&"get-text") {
                    let is_typed = !typed.lock().unwrap().is_empty();
                    let (before, after) = &*shown.lock().unwrap();
                    return Ok(if is_typed { after } else { before }.clone());
                }
                typed.lock().unwrap().push(input.or(args.last().copied()).unwrap_or_default().to_owned());
                Ok(String::new())
            });
            options.kitty_tools.wait = Box::new(|_| {});
        })
        .await;
        let content = json!({ "kind": "tool", "title": "Allow a shell command?",
            "display": [{ "label": "Command", "text": "touch a.txt", "mono": true }], "note": false });
        let id = world.requests.open("antigravity", AGY, None, Some(&content.into())).unwrap();
        let row_id = format!("agy:{AGY}");
        let shown = async || {
            let row = find(&world.scan_with("&text=1").await, &row_id);
            [&row["state"], &row["actionRequired"], &row["approval"]["requestId"]].map(Value::clone)
        };
        // It is hidden until its dialog is on the screen, and no sweep closes it.
        world.clock.add(120_000);
        world.requests.sweep();
        assert_eq!(world.open_id("antigravity", AGY, APPROVAL), None);
        assert!(world.requests.open_requests().iter().any(|request| request.request_id == id));
        assert_eq!(shown().await, [json!("working"), json!(false), Value::Null]);
        assert!(world.requests.set_on_screen(&id, true));
        assert_eq!(world.open_id("antigravity", AGY, APPROVAL).as_ref(), Some(&id));
        assert_eq!(shown().await, [json!("waiting"), json!(true), json!(id)]);

        let decide = async |decision: &str, before: &str, after: &str| {
            *screens.lock().unwrap() = (before.to_owned(), after.to_owned());
            keys.lock().unwrap().clear();
            let body = json!({ "requestId": id, "decision": decision });
            let (status, reply) = world.post(&route(&row_id, "answer"), &body).await;
            (status, reply, keys.lock().unwrap().concat())
        };
        let error = |text: &str| json!({ "error": text });
        // The dialog is gone: the request stays open.
        let gone = decide("allow", "normal prompt\n> ", "").await;
        assert_eq!(gone, (409, error("This request is closed."), String::new()));
        // The dialog stays after the key.
        let stuck = decide("deny", COMMAND, COMMAND).await;
        assert_eq!(stuck, (409, error("Cannot answer in agy now. Answer on the PC."), "4".into()));
        assert_eq!(world.open_id("antigravity", AGY, APPROVAL).as_ref(), Some(&id));
        assert_eq!(decide("allow", COMMAND, "done").await, (200, json!({ "answered": true }), "1".into()));
        assert_eq!(world.open_id("antigravity", AGY, APPROVAL), None);
        assert_eq!(world.reply_of(&id).await, json!({ "state": "answered", "decision": "allow" }));
        assert_eq!(shown().await, [json!("working"), json!(false), Value::Null]);
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 826
#[test]
fn the_raw_registry_wait_not_the_row_state_with_its_grace_keeps_a_claude_approval_open() {
    run(async {
        // The status is of now: the row is still in its grace of 10 s, but the raw wait counts.
        let world =
            World::with_cli_session(Some(json!({ "status": "waiting", "waitingFor": "permission prompt" }))).await;
        let id = world.hold("claude", SESSION, "approval", approval()).await;
        let list = world.client.get("/api/dashboard?force=1").await;
        assert_ne!(find(list.json()["threads"].as_array().unwrap(), CLI_ROW)["state"], "waiting");
        assert!(!list.body.contains("permission"));
        // The PC answered: the next scan closes the request, which the scan before saw as pending.
        world.clock.add(20);
        world.registry(&json!({ "status": "busy", "extra": "changed size" }));
        world.scan().await;
        assert_eq!(world.reply_of(&id).await, json!({ "state": "closed" }));
        // An open question is no wait for an approval: nothing saw this one as pending, so it has the grace of 30 s.
        world.registry(&question_wait());
        let id = world.hold("claude", SESSION, "approval", approval()).await;
        world.scan().await;
        world.registry(&json!({ "status": "busy", "extra": "changed size" }));
        world.scan().await;
        assert_eq!(world.open_id("claude", SESSION, APPROVAL), Some(id));
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 927
#[test]
fn an_approval_that_the_owner_answers_on_the_pc_during_a_question_wait_closes_by_the_socket_rule() {
    run(async {
        let world = World::with_cli_session(Some(question_wait())).await;
        world.ask_in_transcript();
        let questions = json!([{ "question": "Which choice?", "options": [{ "label": "A" }], "multiSelect": false }]);
        let asked = world.hold("claude", SESSION, "question", json!({ "questions": questions })).await;
        let held = world.hold("claude", SESSION, "approval", approval()).await;
        assert_eq!(world.phone_row().await["approval"]["requestId"], *held);
        // The question wait hides the permission dialog: also after the grace of 30 s, the reader neither keeps nor closes the approval.
        world.clock.add(31_000);
        assert_eq!(world.phone_row().await["approval"]["requestId"], *held);
        // The owner answers on the PC, and Claude ends the hook: its wait ends, and no next one comes.
        let port = world.client.port;
        let mut wait = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let head = format!(
            "POST /api/agent/wait/{held} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\norigin: http://127.0.0.1:{port}\r\n\
             x-asb-source-token: {TOKEN}\r\ncontent-length: 0\r\n\r\n"
        );
        wait.write_all(head.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(world.open_id("claude", SESSION, APPROVAL).is_some());
        drop(wait);
        tokio::time::sleep(Duration::from_millis(100)).await;
        pass(4_000).await;
        assert!(world.open_id("claude", SESSION, APPROVAL).is_some(), "in the grace of the socket");
        pass(1_100).await;
        until("the end of the approval", || world.open_id("claude", SESSION, APPROVAL).is_none()).await;
        // The phone loses the approval and keeps the question, and a late decision gets the closed reply.
        let shown = world.phone_row().await;
        assert_eq!((shown.get("approval"), &shown["question"]["requestId"]), (None, &json!(asked)));
        let late = world.post(&route(CLI_ROW, "answer"), &json!({ "requestId": held, "decision": "allow" })).await;
        assert_eq!(late, (409, json!({ "error": CLOSED })));
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 958
#[test]
fn with_no_abort_and_no_next_poll_an_approval_in_a_question_wait_closes_60_s_after_its_last_poll() {
    run(async {
        let world = World::with_cli_session(Some(question_wait())).await;
        world.ask_in_transcript();
        let held = world.hold("claude", SESSION, "approval", approval()).await;
        // The last poll ends by its own time.
        let last_poll = async {
            let path = format!("/api/agent/wait/{held}");
            world.client.send("POST", &path, &[], None).await.json()
        };
        let time = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            pass(30_000).await;
        };
        assert_eq!(tokio::join!(last_poll, time).0, json!({ "state": "open" }));
        // Only the wait gap closes it, at a tick of 5 s: still open before 60 s after the last poll.
        world.clock.add(58_000);
        assert_eq!(world.phone_row().await["approval"]["requestId"], *held);
        pass(5_000).await;
        assert_eq!(world.open_id("claude", SESSION, APPROVAL).as_ref(), Some(&held));
        world.clock.add(2_001);
        pass(5_000).await;
        // No read of the store: a read could close it too.
        assert_eq!(world.phone_row().await.get("approval"), None);
        assert_eq!(world.open_id("claude", SESSION, APPROVAL), None);
        let late = world.post(&route(CLI_ROW, "answer"), &json!({ "requestId": held, "decision": "allow" })).await;
        assert_eq!(late, (409, json!({ "error": CLOSED })));
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 1144: answering uses the cached row without forcing a scan; a scan closes ended waits.
#[test]
fn an_approval_and_a_question_answer_keep_the_cached_row_until_a_scan_closes_ended_waits() {
    run(async {
        let waits = |note: &str| json!({ "status": "waiting", "waitingFor": "permission prompt", "extra": note });
        let world = World::with_cli_session(Some(waits(""))).await;
        let mut plan = approval();
        plan["kind"] = "plan".into();
        let decide = async |id: &str| {
            let body = json!({ "requestId": id, "decision": "allow" });
            world.post(&route(CLI_ROW, "answer"), &body).await
        };
        for (kind, content) in [("tool", approval()), ("plan", plan.clone())] {
            world.clock.add(20);
            world.registry(&waits(kind));
            let id = world.hold("claude", SESSION, "approval", content.clone()).await;
            world.scan().await;
            // Even if the registry file changed since the last scan, answering does not force a reconcile scan.
            world.clock.add(20);
            world.registry(&json!({ "status": "busy", "extra": format!("changed size {kind}") }));
            let list = world.client.get("/api/dashboard?text=1").await.json();
            let kept = find(list["threads"].as_array().unwrap(), CLI_ROW);
            assert_eq!(kept["approval"]["requestId"], *id, "{kind}");
            assert_eq!(decide(&id).await, (200, json!({ "answered": true })), "{kind}");
            assert_eq!(world.reply_of(&id).await, json!({ "state": "answered", "decision": "allow" }), "{kind}");

            // Once a scan observes that the session is no longer waiting, the approval closes.
            world.clock.add(20);
            world.registry(&waits(&format!("second {kind}")));
            let second = world.hold("claude", SESSION, "approval", content).await;
            world.scan().await;
            let (client, path) = (world.client, format!("/api/agent/wait/{second}"));
            let poll = tokio::task::spawn_local(async move { client.send("POST", &path, &[], None).await.json() });
            world.clock.add(20);
            world.registry(&json!({ "status": "busy", "extra": format!("ended {kind}") }));
            world.scan().await;
            assert_eq!(decide(&second).await, (409, json!({ "error": CLOSED })), "{kind}");
            assert_eq!(poll.await.unwrap(), json!({ "state": "closed" }), "{kind}");
        }
        // A question that the last scan saw: its answer makes no new scan, which would close it.
        world.ask_in_transcript();
        world.registry(&question_wait());
        let questions = json!([{ "question": "Q?", "options": [{ "label": "A" }] }]);
        let id = world.hold("claude", SESSION, "question", json!({ "questions": questions })).await;
        world.scan().await;
        world.registry(&json!({ "status": "busy", "extra": "the question ended" }));
        let answer = json!({ "requestId": id, "answers": [{ "selected": ["A"] }] });
        assert_eq!(world.post(&route(CLI_ROW, "answer"), &answer).await, (200, json!({ "answered": true })));
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 848: the state of the row. The routes have their tests in `part_server`.
#[test]
fn a_session_with_a_question_and_an_approval_keeps_both_and_asks_for_action_after_the_grace_of_the_approval() {
    run(async {
        let world = World::with_cli_session(Some(question_wait())).await;
        world.ask_in_transcript();
        let questions = json!([{ "question": "Which choice?", "options": [{ "label": "A" }], "multiSelect": false }]);
        let asked = world.hold("claude", SESSION, "question", json!({ "questions": questions })).await;
        let held = world.hold("claude", SESSION, "approval", approval()).await;
        let mut wanted_approval = approval();
        wanted_approval["requestId"] = (*held).into();
        for (after_ms, is_due) in [(9_999, false), (1, true), (30_000, true)] {
            world.clock.add(after_ms);
            let row = world.phone_row().await;
            assert_eq!([&row["state"], &row["questionPending"]], [&json!("waiting"), &json!(true)]);
            assert_eq!([&row["actionRequired"], &row["actionAttention"]], [is_due, is_due], "{after_ms}");
            if is_due {
                assert_eq!(row["pendingSource"], "user-action");
            }
            assert_eq!(row["question"], json!({ "requestId": asked, "questions": questions }));
            assert_eq!(row["approval"], wanted_approval);
        }
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 790 and `claude-questions.test.mjs` 700
#[test]
fn an_opencode_request_stays_open_while_its_bridge_counts_it_and_closes_when_it_does_not() {
    const ID: &str = "ses_synthetic";
    run(async {
        let row = |wait: &str| {
            let mut row = json!({ "id": ID, "externalId": ID, "provider": "opencode", "source": "opencode-db", "title": "Synthetic",
                "createdAtMs": NOW - 60_000, "updatedAtMs": NOW - 1_000, "lifecycleRunning": true });
            if !wait.is_empty() {
                row[wait] = true.into();
            }
            row
        };
        let world = World::of_threads(Home::new(), &[], with_phone).await;
        let questions =
            json!([{ "question": "Pick one", "options": [{ "label": "A" }, { "label": "B" }], "multiSelect": false }]);
        for (wait, other_wait, name, kind, content) in [
            ("@openCodeApproval", "@openCodeQuestion", "approval", APPROVAL, approval()),
            ("@openCodeQuestion", "@openCodeApproval", "question", QUESTION, json!({ "questions": questions })),
        ] {
            let scan_with = async |wait: &str, after_ms: i64| {
                world.clock.add(after_ms);
                world.rows.replace(vec![row(wait)]);
                world.scan().await;
                world.open_id("opencode", ID, kind)
            };
            let first = world.hold("opencode", ID, name, content.clone()).await;
            assert_eq!(scan_with(wait, 0).await.as_ref(), Some(&first));
            assert_eq!(scan_with(wait, 31_000).await.as_ref(), Some(&first), "{name}");
            // An answer on the PC, or the end of the turn.
            assert_eq!(scan_with("", 0).await, None, "{name}");
            assert_eq!(world.reply_of(&first).await, json!({ "state": "closed" }));
            // A request that the Bridge never counts has 30 s. The wait of the other kind is not its own.
            let second = world.hold("opencode", ID, name, content).await;
            assert_eq!(scan_with(other_wait, 29_000).await.as_ref(), Some(&second), "{name}");
            assert_eq!(scan_with(other_wait, 2_000).await, None, "{name}");
        }
        world.stop().await;
    });
}

/// `claude-questions.test.mjs` 604: the scans. The answer in the terminal has its test in `part_server/answers.rs`.
#[test]
fn an_antigravity_question_closes_when_its_session_works_again_or_its_screen_shows_an_interrupt() {
    run(async {
        let turn = Rc::new(Cell::new(("question", ScreenState::default())));
        let shown = turn.clone();
        let world = World::new(&[], |home, options| {
            with_phone(home, options);
            let now = options.now.clone();
            options.load_rows = Some(Rc::new(move || {
                let (state, screen) = shown.get();
                let live = AgyRowState { live: true, now_ms: now() as f64, screen, ..AgyRowState::default() };
                let thread = agy_thread(&hook_record_of(AGY, state, now(), json!({})), &live);
                let machine = Machine { machine_id: id("a"), name: "desk".into() };
                ready(Ok(board_of_threads(machine, vec![thread], now())))
            }));
        })
        .await;
        let questions = json!([{ "question": "Pick a fruit", "options": [{ "label": "Kiwi" }, { "label": "Plum" }], "multiSelect": false }]);
        let row_id = format!("agy:{AGY}");
        let open = async || world.hold("antigravity", AGY, "question", json!({ "questions": questions })).await;
        let question = async |state: &'static str, screen: ScreenState| {
            turn.set((state, screen));
            world.clock.add(1_000);
            find(&world.scan_with("&text=1").await, &row_id).get("question").cloned()
        };
        let first = open().await;
        let card = |id: &str| json!({ "requestId": id, "questions": questions });
        assert_eq!(question("question", ScreenState::default()).await, Some(card(&first)));
        // The hook never waits on a request, so no sweep closes it.
        world.clock.add(120_000);
        world.requests.sweep();
        assert_eq!(world.open_id("antigravity", AGY, QUESTION).as_ref(), Some(&first));
        assert_eq!(question("working", ScreenState::default()).await, None);
        assert_eq!(world.open_id("antigravity", AGY, QUESTION), None);

        let second = open().await;
        let no_form = ScreenState { form_shown: Some(false), ..ScreenState::default() };
        let mut held = card(&second);
        (held["live"], held["unavailable"]) = (false.into(), AGY_NO_FORM.into());
        assert_eq!(question("question", no_form).await, Some(held));
        let interrupted = ScreenState { interrupted: true, ..ScreenState::default() };
        assert_eq!(question("question", interrupted).await, None);
        assert_eq!(world.open_id("antigravity", AGY, QUESTION), None);
        let answer = json!({ "requestId": second, "answers": [{ "selected": ["Plum"] }] });
        assert_eq!(world.post(&route(&row_id, "answer"), &answer).await, (409, json!({ "error": CLOSED })));
        world.stop().await;
    });
}

fn mcode_row(more: Value) -> Value {
    let mut row = json!({ "id": "row-mcode", "provider": "mcode", "externalId": "key-mcode", "surface": "cli" });
    row.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    row
}

/// A record that the hook of mcode writes.
pub fn hook_record_of(id: &str, state: &str, at_ms: i64, more: Value) -> AgyRecord {
    let mut record =
        json!({ "conversationId": id, "workspace": "/work", "state": state, "stateAtMs": at_ms, "createdAtMs": NOW });
    record.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    agy_record(&record, id, "/home/made-up").unwrap()
}

fn hook_record(state: &str, at_ms: i64) -> AgyRecord {
    hook_record_of("key-mcode", state, at_ms, json!({}))
}

/// `phone-approvals.test.mjs` 1341
#[test]
fn an_mcode_question_closes_with_no_pending_row_and_an_approval_at_the_next_hook_event_of_its_session() {
    run(async {
        let record = Arc::new(Mutex::new(hook_record("question", NOW - 10)));
        let shown = record.clone();
        let world = World::new(&[mcode_row(json!({ "userQuestionBlocking": true }))], |home, options| {
            with_phone(home, options);
            options.mcode_tools.hook_records = Box::new(move |()| vec![shown.lock().unwrap().clone()]);
        })
        .await;
        let questions = json!([{ "question": "Synthetic?", "options": [{ "label": "A" }, { "label": "B" }], "multiSelect": false }]);
        let asked = world.hold("mcode", "key-mcode", "question", json!({ "questions": questions })).await;
        let approved = world.hold("mcode", "key-mcode", "approval", approval()).await;
        let open = || [QUESTION, APPROVAL].map(|kind| world.open_id("mcode", "key-mcode", kind));
        world.scan().await;
        assert_eq!(open(), [Some(asked.clone()), Some(approved.clone())]);
        // No sweep closes them: the hook never waits on a request.
        world.clock.add(120_000);
        world.requests.sweep();
        world.scan().await;
        assert_eq!(open(), [Some(asked.clone()), Some(approved)]);
        // A later hook event of the session closes the approval.
        *record.lock().unwrap() = hook_record("working", world.clock.now());
        world.scan().await;
        assert_eq!(open(), [Some(asked), None]);
        // The question was answered on the PC.
        world.rows.borrow_mut()[0] = mcode_row(json!({ "userQuestionBlocking": false }));
        world.scan().await;
        assert_eq!(open(), [None, None]);
        // An approval of a session whose record is no wait closes at the next scan.
        let late = world.hold("mcode", "key-mcode", "approval", approval()).await;
        assert_eq!(open(), [None, Some(late)]);
        world.scan().await;
        assert_eq!(open(), [None, None]);
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 1377
#[test]
fn an_mcode_approval_of_an_interrupted_turn_closes_when_its_row_is_idle_later_than_the_request() {
    run(async {
        // mcode sends no hook event for the interrupt.
        let world = World::new(&[mcode_row(json!({}))], |home, options| {
            with_phone(home, options);
            options.mcode_tools.hook_records = Box::new(|()| vec![hook_record("question", NOW - 10)]);
        })
        .await;
        let id = world.hold("mcode", "key-mcode", "approval", approval()).await;
        for (state, updated_at_ms, wanted) in
            [("working", NOW + 1, Some(&id)), ("idle", NOW - 1, Some(&id)), ("idle", NOW + 1, None)]
        {
            world.rows.borrow_mut()[0] = mcode_row(json!({ "state": state, "updatedAtMs": updated_at_ms }));
            let row = world.row("row-mcode").await;
            assert_eq!((&row["state"], &row["updatedAtMs"]), (&json!(state), &json!(updated_at_ms)));
            assert_eq!(world.open_id("mcode", "key-mcode", APPROVAL).as_ref(), wanted, "{state} {updated_at_ms}");
        }
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 541. That the row is the one of a wait of the Bridge has its test in `part_rows/stores.rs`.
#[test]
fn a_codex_approval_that_a_phone_holds_shows_on_the_row_and_plays_the_input_sound_one_time() {
    run(async {
        let home = Home::new();
        let rollout = home.at("rollout.jsonl");
        home.put("<home>/rollout.jsonl", &jsonl(&[codex_event("task_started", -10_000)]), NOW - 10_000, 0o600);
        let row = codex_row(ID, &rollout, "Synthetic", "cli", NOW - 10_000);
        home.sql("<home>/.codex/state_5.sqlite", &format!("{CODEX_TABLE}{row}"));
        let sounds = Rc::<RefCell<Vec<Sound>>>::default();
        let played = sounds.clone();
        let world = World::of(home, TestClock::new(), Rows::default(), |home, options| {
            with_phone(home, options);
            options.play_sound = Some(Rc::new(move |sound| played.borrow_mut().push(sound)));
        })
        .await;
        let shown = async || {
            let row = find(&world.scan_with("&text=1").await, ID);
            let flags = ["state", "pending", "actionRequired", "actionAttention"].map(|name| row[name].clone());
            (json!(flags), row["approval"]["requestId"].clone())
        };
        let working = (json!(["working", false, false, false]), Value::Null);
        assert_eq!(shown().await, working);
        let id = world.hold("codex", ID, "approval", approval()).await;
        for _ in 0..2 {
            assert_eq!(shown().await, (json!(["waiting", true, true, true]), json!(id)));
            assert_eq!(*sounds.borrow(), [Sound::Input(InputChange::Approval)]);
        }
        let answer = json!({ "requestId": id, "decision": "allow" });
        assert_eq!(world.post(&route(ID, "answer"), &answer).await, (200, json!({ "answered": true })));
        assert_eq!(shown().await, working);
        assert_eq!(sounds.borrow().len(), 1);
        world.stop().await;
    });
}

#[test]
fn an_open_codex_approval_stays_when_a_scan_cannot_read_codex_and_closes_when_its_session_is_gone() {
    run(async {
        let home = Home::new();
        let rollout = home.at("rollout.jsonl");
        home.put("<home>/rollout.jsonl", &jsonl(&[codex_event("task_started", -10_000)]), NOW - 10_000, 0o600);
        let row = codex_row(ID, &rollout, "Synthetic", "cli", NOW - 10_000);
        home.sql("<home>/.codex/state_5.sqlite", &format!("{CODEX_TABLE}{row}"));
        let world = World::of(home, TestClock::new(), Rows::default(), with_phone).await;
        let id = world.hold("codex", ID, "approval", approval()).await;
        let is_open = async || {
            world.clock.add(1);
            world.scan().await;
            world.open_id("codex", ID, APPROVAL).as_ref() == Some(&id)
        };
        assert!(is_open().await);
        let store = world.home.at(".codex/state_5.sqlite");
        let good = std::fs::read(&store).unwrap();
        std::fs::write(&store, "no database").unwrap();
        assert!(is_open().await, "the store cannot be read");
        std::fs::write(&store, good).unwrap();
        world.home.sql("<home>/.codex/state_5.sqlite", "DELETE FROM threads;");
        assert!(!is_open().await, "the session is gone");
        world.stop().await;
    });
}

/// `claude-questions.test.mjs` 260
#[test]
fn with_no_client_the_engine_closes_a_question_that_the_pc_answered_and_makes_no_scan_without_a_request() {
    run(async {
        let loads = Rc::<Cell<u32>>::default();
        let count = loads.clone();
        let world = World::with_cli_session_and(None, |options| {
            options.on_scan_done = Box::new(move || count.set(count.get() + 1));
        })
        .await;
        world.ask_in_transcript();
        // The time after which an open request makes a scan.
        let next_scan = async || {
            world.clock.add(31_000);
            pass(5_000).await;
        };
        world.client.get("/api/dashboard").await;
        assert_eq!(loads.get(), 1);
        next_scan().await;
        assert_eq!(loads.get(), 1, "no request");
        let questions = json!([{ "question": "Which choice?", "options": [{ "label": "A" }], "multiSelect": false }]);
        let asked = world.hold("claude", SESSION, "question", json!({ "questions": questions })).await;
        let (client, path) = (world.client, format!("/api/agent/wait/{asked}"));
        let poll = tokio::task::spawn_local(async move { client.send("POST", &path, &[], None).await.json() });
        next_scan().await;
        until("the scan of the engine", || loads.get() == 2).await;
        // It is older than the 30 s of a request that no scan sees as pending.
        assert_eq!(world.open_id("claude", SESSION, QUESTION).as_ref(), Some(&asked));
        let answer = json!({ "type": "user", "timestamp": js::to_iso_string(world.clock.now() as f64).unwrap(), "message": { "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": "ask-1", "content": "X" }] } });
        let transcript = format!("<home>/.claude/projects/synthetic-project/{SESSION}.jsonl");
        world.home.append(&transcript, &format!("{answer}\n"), world.clock.now());
        next_scan().await;
        assert_eq!(poll.await.unwrap(), json!({ "state": "closed" }));
        assert_eq!(loads.get(), 3);
        next_scan().await;
        assert_eq!(loads.get(), 3, "no open request");
        world.stop().await;
    });
}

/// `claude-questions.test.mjs` 283
#[test]
fn a_question_that_waits_for_more_than_six_hours_closes_its_request() {
    run(async {
        for (hours, is_kept) in [(5, true), (7, false)] {
            let world = World::with_cli_session(None).await;
            world.ask_at(NOW - hours * 3_600_000);
            let questions = json!([{ "question": "Which choice?", "options": [{ "label": "A" }] }]);
            let asked = world.hold("claude", SESSION, "question", json!({ "questions": questions })).await;
            world.scan().await;
            assert_eq!(world.open_id("claude", SESSION, QUESTION).as_ref(), Some(&asked));
            world.clock.add(30_001);
            world.scan().await;
            assert_eq!(world.open_id("claude", SESSION, QUESTION), is_kept.then(|| asked.clone()), "{hours}");
            if !is_kept {
                assert_eq!(world.reply_of(&asked).await, json!({ "state": "closed" }));
            }
            world.stop().await;
        }
    });
}

/// `phone-approvals.test.mjs` 502: Codex and all other providers open approvals without requiring a phone seen in the last 60 s.
#[test]
fn codex_approvals_open_without_requiring_a_phone_seen_in_the_last_60_s() {
    run(async {
        let can_approve = Rc::new(Cell::new(false));
        let switch = can_approve.clone();
        let world = World::new(&[], |home, options| {
            with_phone(home, options);
            options.approve_ready = Rc::new(move || switch.get());
        })
        .await;
        for (is_on, seen_ago_ms) in [
            (false, Some(0)),
            (true, None),
            (true, Some(61_000)),
            (true, Some(60_001)),
            (true, Some(60_000)),
            (true, Some(59_000)),
        ] {
            can_approve.set(is_on);
            super::phones(&world.home, &(NOW - seen_ago_ms.unwrap_or(0)).into(), seen_ago_ms.is_some());
            for provider in asb_core::requests::PROVIDERS {
                let body = json!({ "provider": provider, "sessionKey": SESSION, "approval": approval() });
                let (status, reply) = world.post("/api/agent/wait", &body).await;
                assert_eq!((status, &reply["wait"]), (200, &json!(true)), "{provider} {is_on} {seen_ago_ms:?}");
                assert!(reply["requestId"].is_string());
            }
            world.requests.close_all(None);
        }
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 521
#[test]
fn the_first_scan_closes_the_codex_waits_with_no_row_of_this_machine_and_plans_at_most_one_more() {
    run(async {
        let loads = Rc::<Cell<u32>>::default();
        let count = loads.clone();
        let (world, members) = World::with_members(&[("b", "member")], |_, options| {
            options.is_service = true;
            options.on_scan_done = Box::new(move || count.set(count.get() + 1));
        })
        .await;
        let row = |id: &str| {
            json!({ "id": format!("codex:{id}"), "externalId": id, "provider": "codex", "surface": "cli", "title": "Made up", "state": "idle",
                "updatedAtMs": NOW - 1_000 })
        };
        world.rows.replace(vec![row("local")]);
        members.list("b", Some((&[row("elsewhere")], json!({}))));
        members.start(&world.board).await;
        let rows = world.scan().await;
        assert!(rows.iter().any(|row| row["remote"] == true && row["externalId"] == "elsewhere"), "{rows:?}");
        let before = loads.get();
        let local = world.hold("codex", "local", "approval", approval()).await;
        // The first command of a new session can come while its thread is not yet in the reader.
        let missing = world.hold("codex", "not-listed-yet", "approval", approval()).await;
        let remote = world.hold("codex", "elsewhere", "approval", approval()).await;
        let poll = async |id: &str| world.client.send("POST", &format!("/api/agent/wait/{id}"), &[], None).await.json();
        let closed = json!({ "state": "closed" });
        assert_eq!(tokio::join!(poll(&missing), poll(&remote)), (closed.clone(), closed));
        assert_eq!(loads.get(), before + 1);
        assert_eq!(world.open_id("codex", "local", APPROVAL), Some(local));
        pass(10_000).await;
        assert!(loads.get() <= before + 2, "{before} {}", loads.get());
        members.group().stop().await;
        world.stop().await;
    });
}

/// `phone-approvals.test.mjs` 1396: approvals keep optional `allowLabel` and `allowAlwaysLabel` for all providers.
#[test]
fn approvals_keep_allow_label_and_allow_always_label_on_the_row_with_text_for_all_providers() {
    run(async {
        let other = json!({ "id": "row-other", "provider": "opencode", "externalId": "key-other", "surface": "cli" });
        let world = World::new(&[mcode_row(json!({})), other], |home, options| {
            with_phone(home, options);
            options.mcode_tools.hook_records = Box::new(|()| vec![hook_record("question", NOW - 10)]);
        })
        .await;
        let mut labeled = approval();
        labeled["allowLabel"] = "Allow once".into();
        labeled["allowAlwaysLabel"] = "Always allow matching actions".into();
        let claude = json!({ "provider": "claude", "sessionKey": SESSION, "approval": labeled });
        let (status, reply) = world.post("/api/agent/wait", &claude).await;
        assert_eq!((status, &reply["wait"]), (200, &json!(true)));
        world.requests.close_all(None);
        let held = [("mcode", "key-mcode", labeled), ("opencode", "key-other", approval())];
        let mut wanted = Vec::new();
        for (provider, session, mut content) in held {
            let id = world.hold(provider, session, "approval", content.clone()).await;
            content["requestId"] = id.into();
            wanted.push(content);
        }
        // The board, and the phone with its device header.
        for headers in [&[][..], &[("x-asb-phone-device-id", "a1b2c3d4e5f6")]] {
            let list = world.client.send("GET", "/api/dashboard?force=1&text=1", headers, None).await.json();
            let rows = list["threads"].as_array().unwrap();
            assert_eq!(["row-mcode", "row-other"].map(|id| find(rows, id)["approval"].clone()), wanted[..]);
        }
        world.stop().await;
    });
}
