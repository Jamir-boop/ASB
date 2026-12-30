//! The questions and approvals of the agents on this PC: the open of a request, the held wait, and the timer that closes the ones that the PC answered.

use std::pin::pin;

use asb_core::js::Lossless;
use asb_core::requests::{
    CODEX_FIRST_MS, RequestKind, answers_for, checked_approval, checked_decision, checked_questions,
};
use asb_engine::questions::RequestAnswer;
use asb_engine::watchers::WatchedPath;

use super::*;

const WAIT: &str = "/api/agent/wait";
const CLAUDE_WAIT: &str = "/api/agent/claude-wait";
const NO_TOKEN: &str = "Use the current ASB source token for agent access.";

pub(super) fn questions() -> Value {
    json!([{ "question": "Synthetic question?", "options": [{ "label": "A" }, { "label": "B" }] }])
}

pub(super) fn approval() -> Value {
    json!({
        "kind": "tool", "title": "Allow Bash?", "display": [{ "label": "Command", "text": "echo synthetic", "mono": true }], "note": true,
    })
}

pub(super) fn tool(provider: &str, key: &str) -> Value {
    json!({ "provider": provider, "sessionKey": key, "approval": approval() })
}

pub(super) fn ask(provider: &str, key: &str) -> Value {
    json!({ "provider": provider, "sessionKey": key, "question": { "questions": questions() } })
}

/// All switches are on, and a phone is there.
async fn start() -> Engine {
    let engine = setup(json!([{ "id": "cli:one", "hidden": { "cliSessionIds": ["one"] } }])).start().await;
    engine.fakes.turn("answer", true);
    engine.fakes.turn("approve", true);
    engine
}

impl Engine {
    /// The reply to the open of a request.
    pub(super) async fn ask(&self, body: &Value) -> Value {
        let answer = self.post(WAIT, body).await;
        assert_eq!((answer.status, answer.header("cache-control")), (200, Some("no-store")), "{body} {answer:?}");
        answer.json()
    }

    /// The ID of a new request.
    pub(super) async fn open(&self, body: &Value) -> String {
        let reply = self.ask(body).await;
        assert_eq!(reply["wait"], true, "{body}");
        str(&reply["requestId"]).to_owned()
    }

    /// The reply to a held wait. The time goes on until it comes.
    pub(super) async fn wait(&self, id: &str) -> Value {
        self.wait_on(&format!("{WAIT}/{id}")).await
    }

    pub(super) async fn wait_on(&self, path: &str) -> Value {
        let body = json!({});
        let mut reply = pin!(self.post(path, &body));
        for _ in 0..200 {
            tokio::select! {
                biased;
                answer = &mut reply => {
                    assert_eq!(answer.status, 200);
                    return answer.json();
                }
                () = async { settle_files().await; tokio::time::advance(Duration::from_secs(1)).await } => {}
            }
        }
        panic!("the wait has no end");
    }

    pub(super) fn is_open(&self, provider: &str, key: &str) -> bool {
        self.requests().for_session(provider, key, None).is_some()
    }
}

fn decision() -> RequestAnswer {
    let approval = checked_approval(&Lossless::from(approval())).unwrap();
    RequestAnswer::Decision(checked_decision(&approval, &Lossless::from(json!({ "decision": "allow" }))).unwrap())
}

/// `claude-questions.test.mjs` 171
#[test]
fn the_wait_routes_check_the_caller_and_the_body_and_open_even_with_switches_off() {
    run(async {
        let engine = start().await;
        let body = json!({ "sessionId": "one", "questions": questions() });
        let text = js::stringify(&body);
        for (path, text) in [(CLAUDE_WAIT, &*text), (WAIT, &js::stringify(&tool("claude", "one")))] {
            for token in ["", "wrong"] {
                let refused = engine.post_with(path, text, &[("x-asb-source-token", token)]).await;
                assert_eq!(refused.error(), (403, NO_TOKEN.to_owned()));
            }
            for header in [("origin", "http://evil.example"), ("sec-fetch-site", "cross-site")] {
                assert_eq!(engine.post_with(path, text, &[header]).await.status, 403);
            }
            assert_eq!(engine.get(path).await.status, 405);
            assert_eq!(engine.post_with(path, &"x".repeat(256 * 1024 + 1), &[]).await.status, 413);
            assert_eq!(engine.post_with(path, "{bad", &[]).await.error(), (400, "Invalid question.".to_owned()));
        }
        for bad in [
            json!({ "sessionId": "one" }),
            json!({ "sessionId": "one", "questions": questions(), "extra": 1 }),
            json!({ "sessionId": "bad id", "questions": questions() }),
            json!({ "sessionId": "x".repeat(129), "questions": questions() }),
            json!({ "sessionId": "one", "questions": [] }),
            // The path of an older client takes only its own body.
            tool("claude", "one"),
            ask("claude", "one"),
        ] {
            assert_eq!(engine.post(CLAUDE_WAIT, &bad).await.status, 400, "{bad}");
        }
        assert_eq!(engine.calls(), NONE);
        // Any running engine accepts hook waits for the local board even with phone switches off or no paired phone.
        for switch in ["answer", "paired"] {
            engine.fakes.turn(switch, false);
            let opened = engine.post(CLAUDE_WAIT, &body).await;
            assert_eq!(opened.header("cache-control"), Some("no-store"));
            assert_eq!(opened.json()["wait"], true);
            engine.requests().close_all(None);
            engine.fakes.turn(switch, true);
        }
        let opened = engine.post(CLAUDE_WAIT, &body).await.json();
        let id = str(&opened["requestId"]).to_owned();
        assert!(id.len() == 32 && opened["wait"] == true && engine.server.has_open_phone_requests());
        for path in [CLAUDE_WAIT, WAIT] {
            let path = format!("{path}/{id}");
            let refused = engine.post_with(&path, "{}", &[("x-asb-source-token", "")]).await;
            assert_eq!(refused.error(), (403, NO_TOKEN.to_owned()));
            for body in ["{\"extra\":1}", "{"] {
                assert_eq!(engine.post_with(&path, body, &[]).await.error(), (400, "Invalid request.".to_owned()));
            }
            let unknown = engine.post(&path.replace(&id, &"0".repeat(32)), &json!({})).await;
            assert_eq!(unknown.error(), (404, "Unknown question.".to_owned()));
            let no_id = engine.post(&path.replace(&id, &"g".repeat(32)), &json!({})).await;
            assert_eq!(no_id.error(), (404, NO_ROUTE.to_owned()));
        }
        // The path of an older client has the same replies.
        let poll = format!("{CLAUDE_WAIT}/{id}");
        assert_eq!(engine.wait_on(&poll).await, json!({ "state": "open" }));
        let (answered, ()) = tokio::join!(engine.wait_on(&poll), async {
            settle_files().await;
            let picked = Lossless::from(json!([{ "selected": ["A"] }]));
            let answers = answers_for(&checked_questions(&Lossless::from(questions())).unwrap(), &picked).unwrap();
            assert!(engine.requests().answer(&id, RequestAnswer::Answers(answers)));
        });
        let wanted = json!({ "state": "answered", "answers": { "Synthetic question?": "A" }, "answerItems": [{ "selected": ["A"] }] });
        assert_eq!(answered, wanted);
        let next = engine.post(CLAUDE_WAIT, &body).await.json();
        let next = str(&next["requestId"]);
        engine.requests().close(next);
        assert_eq!(engine.wait_on(&format!("{CLAUDE_WAIT}/{next}")).await, json!({ "state": "closed" }));
    });
}

/// `claude-questions.test.mjs` 171, its polls
#[test]
fn a_held_wait_ends_with_its_time_the_answer_or_the_close() {
    run(async {
        let engine = start().await;
        let id = engine.open(&tool("claude", "one")).await;
        assert_eq!(engine.wait(&id).await, json!({ "state": "open" }));
        assert!(engine.requests().answer(&id, decision()));
        assert_eq!(engine.wait(&id).await, json!({ "state": "answered", "decision": "allow" }));
        let next = engine.open(&ask("claude", "one")).await;
        let (reply, ()) = tokio::join!(engine.wait(&next), async {
            settle_files().await;
            engine.requests().close(&next);
        });
        assert_eq!(reply, json!({ "state": "closed" }));
        assert!(!engine.server.has_open_phone_requests());
    });
}

/// `claude-questions.test.mjs` 215 and `phone-approvals.test.mjs` 912
#[test]
fn a_request_whose_waiting_client_left_closes_after_a_short_time_and_another_client_still_gets_its_reply() {
    run(async {
        let engine = start().await;
        let id = engine.open(&tool("claude", "one")).await;
        let head = |port| {
            format!(
                "POST {WAIT}/{id} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nX-ASB-Source-Token: {TOKEN}\r\nContent-Length: 2\r\n\r\n{{}}"
            )
        };
        let head = head(engine.port);
        // One of two clients leaves: the request stays open.
        let (gone, stays) = (engine.connect(head.as_bytes()).await, engine.connect(head.as_bytes()).await);
        settle_files().await;
        drop(gone);
        for _ in 0..8 {
            settle_files().await;
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        assert!(engine.is_open("claude", "one"));
        drop(stays);
        // The fakes give a client five seconds for its next wait.
        for _ in 0..12 {
            settle_files().await;
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        settle().await;
        assert!(!engine.is_open("claude", "one"));
        assert_eq!(engine.wait(&id).await, json!({ "state": "closed" }));
    });
}

/// `phone-approvals.test.mjs` 667
#[test]
fn a_wait_opens_regardless_of_switches_and_needs_a_body_with_exactly_one_kind() {
    run(async {
        let engine = start().await;
        for (answer, approve) in [(true, false), (false, true), (false, false)] {
            engine.fakes.turn("answer", answer);
            engine.fakes.turn("approve", approve);
            assert_eq!(engine.ask(&ask("claude", "one")).await["wait"], true);
            assert_eq!(engine.ask(&tool("claude", "one")).await["wait"], true);
            engine.requests().close_all(None);
        }
        engine.fakes.turn("answer", true);
        engine.fakes.turn("approve", true);
        let with = |change: Value| {
            let mut body = tool("claude", "one");
            body.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            body
        };
        let mut untitled = approval();
        untitled["title"] = "".into();
        let mut extra = approval();
        extra["extra"] = 1.into();
        for (body, error) in [
            (with(json!({ "extra": 1 })), "Invalid approval."),
            (with(json!({ "provider": "other" })), "Invalid approval."),
            (with(json!({ "sessionKey": "bad key" })), "Invalid approval."),
            (with(json!({ "sessionKey": "x".repeat(129) })), "Invalid approval."),
            (with(json!({ "question": { "questions": questions() } })), "Invalid approval."),
            (with(json!({ "approval": extra })), "Invalid approval."),
            (with(json!({ "approval": untitled })), "Invalid approval."),
            (with(json!({ "closeBeforeCodexHookEnds": false })), "Invalid approval."),
            (json!({ "provider": "claude", "sessionKey": "one" }), "Invalid question."),
            (json!({ "sessionId": "one", "questions": questions() }), "Invalid question."),
            (
                json!({ "provider": "claude", "sessionKey": "one", "question": { "questions": questions(), "extra": 1 } }),
                "Invalid question.",
            ),
            (
                json!({ "provider": "codex", "sessionKey": "one", "question": { "questions": questions() }, "closeBeforeCodexHookEnds": true }),
                "Invalid question.",
            ),
        ] {
            assert_eq!(engine.post(WAIT, &body).await.error(), (400, error.to_owned()), "{body}");
        }
    });
}

/// `phone-approvals.test.mjs` 502: hook waits always open without requiring a recently seen phone.
#[test]
fn codex_approvals_open_without_a_recently_seen_phone_while_phone_approval_recently_seen_still_tracks_phones() {
    run(async {
        let engine = start().await;
        for (paired, seen) in [(false, false), (true, false), (true, true)] {
            engine.fakes.turn("paired", paired);
            engine.fakes.turn("seen", seen);
            for provider in ["claude", "codex", "opencode", "antigravity", "mcode"] {
                assert_eq!(engine.ask(&tool(provider, "one")).await["wait"], true, "{provider}");
            }
            assert_eq!(engine.server.phone_approval_recently_seen().await.unwrap(), seen);
            engine.requests().close_all(None);
        }
        engine.fakes.turn("paired", false);
        engine.fakes.turn("seen", false);
        engine.fakes.turn("memberReady", false);
        engine.calls();
        for body in [tool("codex", "one"), tool("claude", "one"), ask("claude", "one")] {
            assert_eq!(engine.ask(&body).await["wait"], true);
            assert_eq!(engine.calls(), NONE);
        }
        engine.requests().close_all(None);
        engine.fakes.turn("approve", false);
        engine.fakes.turn("seen", true);
        assert!(!engine.server.phone_approval_recently_seen().await.unwrap());
        assert_eq!(engine.ask(&tool("codex", "one")).await["wait"], true);
    });
}

/// The app-server approvals of ASB Bridge have a PC dialog that stays open; the hook has none.
#[test]
fn only_a_codex_approval_of_the_hook_closes_by_itself() {
    run(async {
        let engine = start("questions").await;
        let mut of_hook = tool("codex", "one");
        of_hook["closeBeforeCodexHookEnds"] = true.into();
        let id = engine.open(&of_hook).await;
        assert!(engine.is_open("codex", "one"));
        engine.time(CODEX_FIRST_MS).await;
        assert_eq!(engine.wait(&id).await, json!({ "state": "closed" }));
        let id = engine.open(&tool("codex", "one")).await;
        engine.time(CODEX_FIRST_MS + 100).await;
        assert!(engine.is_open("codex", "one"));
        assert!(engine.requests().answer(&id, decision()));
        assert_eq!(engine.wait(&id).await, json!({ "state": "answered", "decision": "allow" }));
    });
}

/// `phone-approvals.test.mjs` 695
#[test]
fn the_check_of_open_code_opens_nothing_and_uses_the_same_rules() {
    run(async {
        let engine = start().await;
        let check = |key: &str| json!({ "provider": "opencode", "sessionKey": key, "checkApproval": true });
        let with = |change: Value| {
            let mut body = check("new");
            body.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            body
        };
        for body in [
            with(json!({ "provider": "codex" })),
            with(json!({ "sessionKey": "bad key" })),
            with(json!({ "checkApproval": false })),
            with(json!({ "approval": approval() })),
        ] {
            assert_eq!(engine.post(WAIT, &body).await.status, 400, "{body}");
        }
        for switch in ["approve", "paired"] {
            engine.fakes.turn(switch, false);
            assert_eq!(engine.ask(&check("new")).await, json!({ "wait": true }));
            engine.fakes.turn(switch, true);
        }
        assert_eq!(engine.ask(&check("new")).await, json!({ "wait": true }));
        assert!(!engine.requests().has_requests());
        let first = engine.open(&tool("opencode", "ses_0")).await;
        for number in 1..128 {
            engine.open(&tool("opencode", &format!("ses_{number}"))).await;
        }
        assert_eq!(engine.ask(&check("new")).await, json!({ "wait": false }));
        assert_eq!(engine.ask(&check("ses_0")).await, json!({ "wait": true }));
        assert_eq!(engine.requests().for_session("opencode", "ses_0", None).unwrap().request_id, first);
        let full = engine.post(WAIT, &tool("opencode", "new")).await;
        assert_eq!(full.error(), (503, "Too many open questions.".to_owned()));
        assert_eq!(engine.loads(), 0);
    });
}

/// `phone-approvals.test.mjs` 848, without the answers: a request replaces only the open one of its kind.
#[test]
fn a_session_can_have_a_question_and_an_approval_and_each_one_its_own_replacement() {
    run(async {
        let engine = start().await;
        let (asked, held) = (engine.open(&ask("claude", "one")).await, engine.open(&tool("claude", "one")).await);
        let newer = engine.open(&ask("claude", "one")).await;
        assert!(engine.requests().was_replaced(&asked) && !engine.requests().was_replaced(&held));
        assert_eq!(engine.wait(&asked).await, json!({ "state": "closed" }));
        let row = row(&json!({ "id": "cli:one", "hidden": { "cliSessionIds": ["one"] } }));
        let open: Vec<Value> =
            engine.server.open_requests(&row).iter().map(|request| request.to_value()["requestId"].clone()).collect();
        assert_eq!(open, [json!(held), json!(newer)]);
        // The approval off: the board still shows it.
        engine.fakes.turn("approve", false);
        let rows = engine.get("/api/dashboard?text=1").await.json()["threads"].clone();
        assert_eq!(
            (&rows[0]["approval"]["requestId"], &rows[0]["question"]["requestId"]),
            (&json!(held), &json!(newer))
        );
    });
}

/// `phone-approvals.test.mjs` 573: only Codex shows its approval in the list of the board by itself.
#[test]
fn a_codex_request_makes_one_scan_for_its_open_and_one_for_its_end() {
    run(async {
        let engine = start().await;
        let _ = engine.server.dashboard(false).await;
        let scans = async || {
            let before = engine.fakes.loads.get();
            engine.time(300).await;
            engine.fakes.loads.get() - before
        };
        for is_answered in [true, false] {
            let id = engine.open(&tool("codex", "key")).await;
            assert_eq!(scans().await, 1);
            if is_answered {
                engine.requests().answer(&id, decision());
            } else {
                engine.requests().close(&id);
                engine.requests().close(&id);
            }
            assert_eq!(scans().await, 1);
        }
        for provider in ["claude", "opencode", "antigravity"] {
            let id = engine.open(&tool(provider, "key")).await;
            engine.requests().close(&id);
        }
        assert_eq!(scans().await, 0);
    });
}

/// `claude-questions.test.mjs` 260: the scan that sees the end of a question has its tests with the readers.
#[test]
fn the_engine_scans_by_itself_only_while_a_request_is_open_and_closes_one_that_nobody_waits_for() {
    run(async {
        let folder = short_folder();
        let path = WatchedPath {
            path: at(&folder, ""),
            source: None,
            recursive: false,
            optional: false,
            accepts: Rc::new(|_, _| true),
        };
        let start = setup(json!([])).start_with(|snapshot, options| {
            // With good watches, the engine scans each 5 minutes.
            snapshot.watch_paths = Some(Rc::new(move || {
                let paths = vec![path.clone()];
                Box::pin(async { Ok(paths) })
            }));
            options.question_tick = Duration::from_secs(5);
        });
        let engine = start.await;
        settle_files().await;
        engine.server.dashboard(true).await.unwrap();
        engine.fakes.turn("answer", true);
        let ticks = async |count| {
            let loads = engine.loads();
            for _ in 0..count {
                engine.time(5_000).await;
            }
            engine.loads() - loads
        };
        assert_eq!(ticks(12).await, 0);
        let id = engine.open(&ask("claude", "one")).await;
        // The time between two scans is 30 s.
        assert_eq!((ticks(5).await, ticks(1).await), (0, 1));
        // The hook waits again and again.
        assert_eq!(engine.wait(&id).await["state"], "open");
        assert_eq!(ticks(6).await, 1);
        assert!(engine.is_open("claude", "one"));
        assert!(ticks(12).await > 0);
        assert!(!engine.is_open("claude", "one"));
        assert_eq!(engine.wait(&id).await["state"], "closed");
        assert_eq!(ticks(24).await, 0);
        assert!(!engine.requests().has_requests());
    });
}

/// The watch of the agy screen (`asb-server.mjs` 1170)
#[test]
fn an_agy_approval_starts_a_watch_of_its_screen_that_ends_with_the_server() {
    run(async {
        let engine = start().await;
        engine.open(&ask("antigravity", "one")).await;
        engine.open(&tool("claude", "one")).await;
        assert_eq!(engine.calls(), NONE);
        let id = engine.open(&tool("antigravity", "one")).await;
        assert_eq!(engine.calls(), [json!(["watchAgy", id, "one", approval()])]);
        // The list has the approval only while its dialog is on the screen.
        assert!(engine.requests().for_session("antigravity", "one", Some(RequestKind::Approval)).is_none());
        engine.server.close_all_connections();
        engine.server.close().await;
        assert_eq!(engine.calls(), [json!(["watchEnd", id])]);
    });
}
