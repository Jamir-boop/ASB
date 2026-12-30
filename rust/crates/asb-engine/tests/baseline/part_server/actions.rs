//! The actions on one row: the marks, the pins, and the open with its `asb-raise` event.

use asb_core::local_http::DEFAULT_BODY_LIMIT;

use super::*;

const OPEN: &str = "/api/threads/one/open";
const INVALID: &str = "Invalid ASB session action.";
const FAILED: &str = "Failed to open thread";
const MARKS: [&str; 10] = [
    "mark-unread",
    "mark-read",
    "pin",
    "unpin",
    "discard-result",
    "keep-result",
    "drawer-in",
    "drawer-out",
    "mute",
    "unmute",
];

fn one() -> Value {
    json!([{ "id": "one" }])
}

impl Engine {
    async fn act(&self, id: &str, action: &str, body: &str) -> Answer {
        self.post_with(&format!("/api/threads/{id}/{action}"), body, &[]).await
    }

    /// The targets of the `asb-raise` events since the last call.
    async fn raises(&self, client: &Client) -> Vec<Value> {
        client.data(self, "asb-raise").await
    }
}

/// `switchboard.test.mjs` 1111 and 1893, `drawer.test.mjs` 428, `pending-tracker.test.mjs` 651, and `local-clients-contract.test.mjs` 92
#[test]
fn each_action_needs_a_local_origin_its_own_body_and_a_known_row() {
    run(async {
        let engine = setup("rows", one()).start().await;
        let invalid = (400, INVALID.to_owned());
        for action in MARKS.into_iter().chain(["move-pin"]) {
            let path = format!("/api/threads/one/{action}");
            assert_eq!(engine.get(&path).await.status, 405, "{action}");
            for header in [
                ("origin", ""),
                ("origin", "https://example.com"),
                ("sec-fetch-site", "cross-site"),
                ("host", "attacker.test"),
            ] {
                assert_eq!(engine.post_with(&path, "{}", &[header]).await.status, 403, "{action} {header:?}");
            }
            for body in [
                "[]",
                "null",
                "{\"enabled\":true}",
                "{\"command\":\"bad\"}",
                "{\"durationMs\":1000}",
                "{\"next\":false}",
            ] {
                assert_eq!(engine.act("one", action, body).await.error(), invalid, "{action} {body}");
            }
            let malformed = engine.act("one", action, "{").await;
            assert_eq!(malformed.error(), (400, "Cannot update this ASB session.".to_owned()), "{action}");
        }
        // Only a discard can wait for the next task.
        for action in MARKS.into_iter().filter(|action| *action != "discard-result") {
            assert_eq!(engine.act("one", action, "{\"next\":true}").await.error(), invalid, "{action}");
        }
        assert_eq!((engine.loads(), engine.calls()), (0, vec![]));
        for action in MARKS {
            assert_eq!(engine.act("missing", action, "{}").await.error(), (404, "Thread not found".to_owned()));
            assert_eq!(engine.act("%E0%A4%A", action, "{}").await.error(), invalid);
            let answer = engine.act("one", action, "{}").await;
            assert_eq!((answer.status, &answer.json()["threadId"]), (200, &json!("one")), "{action}");
        }
        assert_eq!(engine.calls().len(), MARKS.len());
    });
}

/// `pending-tracker.test.mjs` 56 and 185, `switchboard.test.mjs` 1893, and the ends of the drawer
#[test]
fn a_mute_and_a_drawer_end_after_an_allowed_time_and_a_discard_can_wait_for_the_next_task() {
    run(async {
        let engine = setup("rows", one()).start().await;
        let untimed = |name: &str, end: Value| json!(["mark", "one", name, end, NOW]);
        for (action, durations, name) in [
            ("mute", &[1_800_000, 3_600_000, 28_800_000, 86_400_000][..], "mute"),
            ("drawer-in", &asb_core::limits::DRAWER_DURATIONS_MS, "drawer"),
        ] {
            for duration in durations {
                assert_eq!(engine.act("one", action, &format!("{{\"durationMs\":{duration}}}")).await.status, 200);
                assert_eq!(engine.calls(), [untimed(name, (NOW + duration).into())], "{action}");
            }
            for body in [
                "{\"durationMs\":1000}",
                "{\"durationMs\":\"3600000\"}",
                "{\"durationMs\":3600000.5}",
                "{\"durationMs\":3600000,\"x\":1}",
                "{\"next\":true}",
            ] {
                assert_eq!(engine.act("one", action, body).await.error(), (400, INVALID.to_owned()), "{action} {body}");
            }
            assert_eq!(engine.act("one", action, "{}").await.json()["thread"]["marked"], name);
            assert_eq!(engine.calls(), [untimed(name, json!(0))]);
        }
        for (action, name) in [("unmute", "mute"), ("drawer-out", "drawer")] {
            let refused = engine.act("one", action, "{\"durationMs\":3600000}").await;
            assert_eq!(refused.error(), (400, INVALID.to_owned()), "{action}");
            assert_eq!(engine.act("one", action, "{}").await.status, 200);
            assert_eq!(engine.calls(), [untimed(name, Value::Null)]);
        }
        let loads = engine.loads();
        for (body, is_next) in [("{}", false), ("{\"next\":true}", true)] {
            assert_eq!(engine.act("one", "discard-result", body).await.status, 200);
            assert_eq!(engine.calls(), [json!(["mark", "one", "discard", true, is_next])]);
        }
        // A late click must see the state of the row now, so each one has a scan of its own.
        assert_eq!(engine.loads(), loads + 2);
        for body in [
            "{\"next\":false}",
            "{\"next\":1}",
            "{\"next\":\"true\"}",
            "{\"next\":null}",
            "{\"next\":true,\"extra\":1}",
        ] {
            assert_eq!(engine.act("one", "discard-result", body).await.error(), (400, INVALID.to_owned()), "{body}");
        }
        assert_eq!(engine.act("one", "keep-result", "{\"next\":true}").await.status, 400);
        assert_eq!(engine.act("one", "keep-result", "{}").await.status, 200);
        assert_eq!(engine.calls(), [json!(["mark", "one", "discard", false, false])]);
        assert_eq!(engine.loads(), loads + 2);
    });
}

/// `switchboard.test.mjs` 1210, `drawer.test.mjs` 428, and the text of an error of the marks
#[test]
fn a_pin_moves_beside_a_known_row_and_only_an_error_for_the_user_is_shown() {
    run(async {
        let engine = setup("rows", json!([{ "id": "a" }, { "id": "b" }])).start().await;
        for (action, body, change, target) in [
            ("pin", "{}", "pin", Value::Null),
            ("move-pin", "{\"targetId\":\"b\",\"placement\":\"after\"}", "after", json!("b")),
            ("move-pin", "{\"placement\":\"before\",\"targetId\":\"b\"}", "before", json!("b")),
            ("move-pin", "{\"direction\":\"up\"}", "up", Value::Null),
            ("move-pin", "{\"direction\":\"down\"}", "down", Value::Null),
            ("unpin", "{}", "unpin", Value::Null),
        ] {
            let answer = engine.act("a", action, body).await;
            assert_eq!(
                answer.json(),
                json!({ "changed": true, "threadId": "a", "pinnedOrder": ["a", "two"] }),
                "{action}"
            );
            assert_eq!(engine.calls(), [json!(["pin", "a", change, target])]);
        }
        let unknown = engine.act("a", "move-pin", "{\"targetId\":\"unknown\",\"placement\":\"before\"}").await;
        assert_eq!(unknown.error(), (404, "Thread not found".to_owned()));
        for body in
            ["{\"direction\":\"left\"}", "{}", "{\"targetId\":\"b\"}", "{\"targetId\":1,\"placement\":\"after\"}"]
        {
            assert_eq!(engine.act("a", "move-pin", body).await.error(), (400, INVALID.to_owned()), "{body}");
        }
        assert_eq!(engine.calls(), NONE);
        for (status, message) in [(400, "Made up."), (500, "Cannot update this ASB session.")] {
            for (name, action) in [("pin", "pin"), ("mark", "mark-read")] {
                engine.fakes.fail(name, status, "Made up.");
                assert_eq!(engine.act("a", action, "{}").await.error(), (status, message.to_owned()), "{action}");
            }
        }
        // A 400 with no text for the user, for example `drawer-out` of a row that is not in the drawer.
        engine.fakes.fail("mark", 400, "Made up.");
        engine.fakes.faults.borrow_mut()["mark"]["expose"] = false.into();
        let hidden = engine.act("a", "drawer-out", "{}").await;
        assert_eq!(hidden.error(), (400, "Cannot update this ASB session.".to_owned()));
    });
}

/// `drawer.test.mjs` 464
#[test]
fn a_successful_action_sends_one_event_with_its_reason() {
    run(async {
        let engine = setup("rows", one()).start().await;
        engine.get("/api/dashboard").await;
        tick().await;
        let events = engine.events("").await;
        assert_eq!(engine.act("one", "drawer-in", "{\"a\":1}").await.status, 400);
        engine.fakes.fail("mark", 400, "Made up.");
        assert_eq!(engine.act("one", "drawer-out", "{}").await.status, 400);
        *engine.fakes.faults.borrow_mut() = json!({});
        for (action, reason) in [
            ("drawer-in", "asb-drawer"),
            ("drawer-out", "asb-drawer"),
            ("mark-read", "asb-read"),
            ("mark-unread", "asb-unread"),
            ("mute", "asb-mute"),
            ("discard-result", "asb-discard"),
            ("pin", "asb-pins"),
        ] {
            assert_eq!(engine.act("one", action, "{}").await.status, 200);
            tick().await;
            let changes = events.data(&engine, "dashboard").await;
            // The scan of a discard has an event too.
            let reasons =
                changes.iter().map(|change| str(&change["reason"])).filter(|reason| reason.starts_with("asb-"));
            assert_eq!(reasons.collect::<Vec<_>>(), [reason], "{action}");
        }
    });
}

/// `asb-server.test.mjs` 182, `switchboard.test.mjs` 758 and 1165
#[test]
fn an_open_takes_an_empty_body_or_a_target_and_one_wayland_token_and_no_other_shape() {
    run(async {
        let engine = setup("", one()).start().await;
        // A program can send no body at all.
        assert_eq!(engine.request("POST", OPEN, &[], None).await.status, 200);
        for body in ["", " \n", "{}"] {
            assert_eq!(engine.post_with(OPEN, body, &[]).await.status, 200, "{body:?}");
        }
        assert_eq!(engine.calls(), vec![json!(["open", "one", "", null]); 4]);
        let token = "token_1a2B-3c4D:5e6F";
        let accepted = engine.post(OPEN, &json!({ "activationToken": token })).await;
        assert_eq!((accepted.status, accepted.body.contains(token)), (200, false));
        assert_eq!(
            accepted.json(),
            json!({ "opened": true, "method": "made-up", "threadId": "one", "provider": "codex" })
        );
        assert_eq!(engine.calls(), [json!(["open", "one", token, null])]);
        for body in [
            json!({ "via": "kitty" }),
            json!({ "via": null }),
            json!({ "via": ["cli"] }),
            json!({ "via": "cli", "extra": 1 }),
            json!({ "activationToken": "has space" }),
            json!({ "activationToken": "x".repeat(257) }),
            json!({ "activationToken": "bad\u{7}token" }),
            json!({ "activationToken": 7 }),
            json!({ "activationToken": null }),
            json!({ "activationToken": "" }),
            json!({ "activationToken": ["a"] }),
            json!({ "activationToken": "ok-token", "extra": true }),
            json!({ "other": "x-value" }),
            json!([]),
            json!(null),
        ] {
            let refused = engine.post(OPEN, &body).await;
            assert_eq!(refused.body, format!("{{\"error\":\"{INVALID}\"}}"), "{body}");
        }
        assert_eq!(engine.post_with(OPEN, "{", &[]).await.error(), (400, INVALID.to_owned()));
        // The baseline answers a body that is too large with the general error of an open.
        let large = json!({ "activationToken": "x".repeat(DEFAULT_BODY_LIMIT) });
        assert_eq!(engine.post(OPEN, &large).await.error(), (500, FAILED.to_owned()));
        assert_eq!(engine.act("missing", "open", "{}").await.status, 404);
        assert_eq!(engine.get(OPEN).await.status, 405);
        for header in [("origin", ""), ("origin", "http://127.0.0.1:1"), ("sec-fetch-site", "cross-site")] {
            assert_eq!(engine.post_with(OPEN, "{}", &[header]).await.status, 403);
        }
        assert_eq!(engine.calls(), NONE);
    });
}

/// `asb-server.test.mjs` 168, and the last assertion of `pi-data.test.mjs` 305
#[test]
fn an_open_passes_the_chosen_target_and_refuses_one_that_the_row_does_not_have() {
    run(async {
        let threads = json!([
            { "id": "one", "provider": "opencode", "openChoice": true, "opensInRune": true },
            { "id": "two", "provider": "opencode", "opensInRune": true },
            { "id": "live", "provider": "pi" },
            { "id": "closed", "provider": "pi", "canResume": true, "appDeepLink": "made-up://closed" },
        ]);
        let engine = setup("", threads).start().await;
        for via in ["cli", "rune"] {
            let answer = engine.post(OPEN, &json!({ "via": via, "activationToken": "abc" })).await;
            assert_eq!((answer.status, &answer.json()["provider"]), (200, &json!("opencode")));
            assert_eq!(engine.calls(), [json!(["open", "one", "abc", via])]);
        }
        for (id, via) in [("two", "cli"), ("live", "resume")] {
            let refused = engine.act(id, "open", &format!("{{\"via\":\"{via}\"}}")).await;
            let detail = "This session cannot open from ASB.";
            assert_eq!((refused.status, refused.json()), (500, json!({ "error": FAILED, "detail": detail })));
        }
        assert_eq!(engine.calls(), NONE);
        let resumed = engine.act("closed", "open", "{\"via\":\"resume\"}").await.json();
        assert_eq!((&resumed["provider"], &resumed["appDeepLink"]), (&json!("pi"), &json!("made-up://closed")));
    });
}

/// `asb-server.test.mjs` 215 and 151
#[test]
fn a_second_open_shares_the_first_one_and_the_next_read_has_a_scan_from_after_the_open() {
    run(async {
        let engine = setup("", json!([{ "id": "one", "unread": true }])).start().await;
        let unread = async |query: &str| {
            let answer = engine.get(&format!("/api/dashboard{query}")).await;
            answer.json()["threads"][0]["unread"].clone()
        };
        assert_eq!(unread("").await, true);
        engine.fakes.hold("open");
        let body = |token: &str| json!({ "activationToken": token });
        let (first, second) = (body("first"), body("second"));
        let (a, b, ()) = tokio::join!(engine.post(OPEN, &first), engine.post(OPEN, &second), async {
            until("open", || engine.fakes.calls.borrow().iter().any(|call| call[0] == "open")).await;
            settle_files().await;
            // This scan ends while the app opens.
            assert_eq!(unread("?force=1").await, true);
            engine.change_board(|board| board["threads"][0]["unread"] = false.into());
            engine.fakes.release("open");
        });
        assert_eq!((a.status, b.status), (200, 200));
        let opens = engine.calls();
        assert_eq!(opens.len(), 1);
        assert!(["first", "second"].contains(&str(&opens[0][2])));
        assert_eq!((unread("").await, engine.loads()), (json!(false), 3));
    });
}

/// `asb-raise-event.test.mjs`
#[test]
fn an_open_sends_one_raise_event_for_its_window_and_not_again_in_two_seconds() {
    run(async {
        let threads = json!([{ "id": "one" }, { "id": "claude" }, { "id": "resume" }, { "id": "none" }]);
        let engine = setup("", threads).start().await;
        let events = engine.events("").await;
        let open = async |id: &str| engine.act(id, "open", "{}").await.status;
        assert_eq!(open("none").await, 200);
        assert_eq!(engine.raises(&events).await, NONE);
        engine.fakes.fail("open", 0, "Made up.");
        let failed = engine.post(OPEN, &json!({})).await;
        assert_eq!((failed.status, &failed.json()["detail"]), (500, &json!("Made up.")));
        assert_eq!(engine.raises(&events).await, NONE);
        *engine.fakes.faults.borrow_mut() = json!({});
        let app = json!({ "app": "one.desktop" });
        assert_eq!(open("one").await, 200);
        engine.clock.add(1_999);
        assert_eq!(open("one").await, 200);
        assert_eq!(engine.raises(&events).await, std::slice::from_ref(&app));
        // Another target goes at once, and a title makes a window another one.
        for id in ["claude", "claude", "resume"] {
            assert_eq!(open(id).await, 200);
        }
        let windows = [json!({ "window": { "pid": 5 } }), json!({ "window": { "pid": 5, "title": "Made up" } })];
        assert_eq!(engine.raises(&events).await, windows);
        engine.clock.add(2_000);
        assert_eq!(open("one").await, 200);
        assert_eq!(engine.raises(&events).await, [app]);
    });
}
