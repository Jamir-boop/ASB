//! The tools of `test/asb-connector.test.mjs`, and the requests that count wrong paths.

use asb_engine::connector::{board_summary, label_from_title};
use asb_engine::http::ServerSettings;

use super::*;

const DASHBOARD: &str = "/phone/v1/dashboard";
const UNREACHABLE: &str = "connect ECONNREFUSED";

/// The routes since the last call of this function.
fn routes(world: &World) -> Vec<String> {
    world.asked.take().into_iter().map(|(_, route, _, _)| route).collect()
}

fn summary(threads: Value) -> Value {
    summary_of(json!({ "threads": threads }), 200)
}

fn summary_of(dashboard: Value, limit: usize) -> Value {
    js::parse(&js::stringify_lossless(&board_summary(&lossless(&dashboard), limit).unwrap())).unwrap()
}

/// One field of each row.
fn column(summary: &Value, name: &str) -> Vec<Value> {
    summary["sessions"].as_array().unwrap().iter().map(|row| row[name].clone()).collect()
}

/// A made-up gateway with these rows, whose other routes give `answer`.
fn with_rows(world: &World, threads: Value) -> impl Fn(Answer) {
    let answer = Rc::new(RefCell::new(ok(json!({ "opened": true }))));
    let given = answer.clone();
    world.answer(
        move |route| if route == DASHBOARD { ok(json!({ "threads": threads })) } else { given.borrow().clone() },
    );
    move |next| drop(answer.replace(next))
}

#[test]
fn open_session_reports_the_open_replies_of_asb() {
    limited(async {
        let world = World::new(three_accounts());
        let rows = json!([{ "id": "row", "canOpen": true, "provider": "claude-desktop-code", "surface": "app" }]);
        let answer = with_rows(&world, rows);
        let service = world.serve(None).await;
        let open = async || service.tool("a", "open_session", json!({ "session_id": "row" })).await;
        assert_eq!(
            open().await,
            (
                false,
                "Opened in the app on the PC. ASB cannot wake this Claude Desktop session, and the app starts it only when the owner sends a message in it there, so send_message cannot reach it until then. Do not poll board for it; ask the owner to send a message in the app."
                    .into()
            )
        );
        world.asked.take();
        let replies = [
            (ok(json!({ "opened": false })), "ASB did not open the session."),
            (reply(500, json!({ "error": "Failed to open thread", "detail": "busy" })), "busy"),
            (reply(404, json!({ "error": "Thread not found." })), "Thread not found."),
            (Ok((502, None)), "ASB returned HTTP 502."),
            (
                reply(401, json!({ "error": "Unknown device.", "detail": "x" })),
                "This connector is not paired with ASB now. On the PC, run: asb connector unpair --name default, then asb connector pair --name default.",
            ),
            (Err((UNREACHABLE, false)), "Cannot reach ASB on the PC: connect ECONNREFUSED"),
        ];
        for (given, expected) in &replies {
            answer(given.clone());
            assert_eq!(open().await, (true, (*expected).into()));
        }
        let mut opens = world.asked.take();
        opens.retain(|(_, route, _, _)| route != DASHBOARD);
        let expected = (secret("a").to_lowercase(), "/phone/v1/threads/row/open".into(), "POST", Some("{}".into()));
        assert_eq!(opens, vec![expected; replies.len()]);
    });
}

#[test]
fn open_session_resumes_a_closed_cli_row_with_via_resume_at_most_60_an_hour_for_each_account() {
    const STARTED: &str = "Started the session in a new terminal window on the PC. Do not call open_session for it again for 30 s. Call board until can_message is true, then send_message.";
    limited(async {
        let world = World::new(three_accounts());
        world.now.set(10_000_000.0);
        let rows = json!([
            { "id": "closed", "canOpen": false, "canResume": true, "reference": "asb:1/x/y/z/w", "compactReference": "asb:0a1b/closed00" },
            { "id": "app", "canOpen": true, "canResume": true }]);
        let answer = with_rows(&world, rows);
        let service = world.serve(None).await;
        let open = async |session: &str| service.tool("a", "open_session", json!({ "session_id": session })).await;
        let last_open = || {
            let mut opens = world.asked.take();
            opens.retain(|(_, route, _, _)| route != DASHBOARD);
            opens.pop().map(|(_, route, _, body)| (route, body.unwrap()))
        };
        assert_eq!(open("asb:0a1b/closed00").await, (false, STARTED.into()));
        assert_eq!(last_open(), Some(("/phone/v1/threads/closed/open".into(), r#"{"via":"resume"}"#.into())));
        // A row that can open opens plainly and never counts as a resume.
        assert!(!open("app").await.0);
        assert_eq!(last_open(), Some(("/phone/v1/threads/app/open".into(), "{}".into())));
        // A failed resume gives its slot back.
        for failed in [
            reply(500, json!({ "error": "Failed to open thread", "detail": "busy" })),
            ok(json!({ "opened": false })),
            Err((UNREACHABLE, false)),
        ] {
            answer(failed);
            assert!(open("closed").await.0);
        }
        answer(ok(json!({ "opened": true })));
        for _ in 0..59 {
            assert_eq!(open("closed").await.1, STARTED);
        }
        last_open();
        let refused = "This account started 60 sessions on the PC in the last hour. Wait before you start more.";
        assert_eq!(open("closed").await, (true, refused.into()));
        assert_eq!(last_open(), None);
        // Plain opens have no connector limit.
        assert!(!open("app").await.0);
        world.now.set(world.now.get() + 3_600_000.0);
        assert_eq!(open("closed").await.1, STARTED);
    });
}

#[test]
fn a_send_that_asb_did_not_confirm_is_not_reported_as_not_sent() {
    limited(async {
        let world = World::new(three_accounts());
        let rows = json!([{ "id": "row", "provider": "codex" },
            { "id": "app", "provider": "claude-desktop-code", "surface": "app", "compactReference": "asb:0a1b/app00000" }]);
        let answer = with_rows(&world, rows);
        let service = world.serve(None).await;
        let send = async |session: &str| {
            let (is_error, text) =
                service.tool("a", "send_message", json!({ "session_id": session, "text": "Hello" })).await;
            assert!(is_error, "{text}");
            text
        };
        answer(Err(("ASB did not answer in time.", true)));
        assert!(send("row").await.contains("may have arrived"));
        // The engine asks for a second try with the same message ID, which this tool cannot give.
        answer(reply(503, json!({ "error": "Not confirmed. Try again: the session gets it only once." })));
        assert!(send("row").await.contains("may have arrived"));
        assert!(!routes(&world).contains(&DASHBOARD.to_owned()));
        answer(reply(409, json!({ "error": "Open the session on the PC to send a message." })));
        let hint = "Open the session on the PC to send a message. Call open_session with this session_id, then call board until can_message is true.";
        let not_started = "This Claude Desktop session is not started, and ASB cannot wake it. The app starts it only when the owner sends a message in it on the PC. open_session cannot start it.";
        let [row, app] = ["row", "app"].map(|id| format!("/phone/v1/threads/{id}/message"));
        for (session, expected, asked) in [
            ("row", hint, [&*row, DASHBOARD]),
            ("app", not_started, [&*app, DASHBOARD]),
            ("asb:0a1b/app00000", not_started, [DASHBOARD, &*app]),
        ] {
            assert_eq!(send(session).await, expected);
            assert_eq!(routes(&world), asked);
        }
        for error in [
            "Two session lists on this PC name this session. ASB cannot tell which one gets the message.",
            "This session cannot take typing from the phone. Send it on the PC. Run the session in kitty or tmux to send from the phone.",
        ] {
            answer(reply(409, json!({ "error": error })));
            assert_eq!(send("row").await, error);
        }
        answer(Err((UNREACHABLE, false)));
        assert!(send("row").await.starts_with("Cannot reach ASB on the PC"));
        assert!(send(&"é".repeat(200)).await.starts_with("Give session_id"));
        // Without the rows, the hint stays.
        world.answer(|route| {
            if route == DASHBOARD {
                Err((UNREACHABLE, false))
            } else {
                reply(409, json!({ "error": "Open the session on the PC to send a message." }))
            }
        });
        assert_eq!(send("app").await, hint);
        assert_eq!(service.post("a", &[], &"x".repeat(300 * 1024)).await.status, 413);
    });
}

#[test]
fn send_message_takes_the_asb_reference_of_a_session_and_sends_to_its_board_row() {
    limited(async {
        let world = World::new(three_accounts());
        let full = "asb:1/0a1b2c3d4e5f6071/source-1/0123456789abcdef0123456789abcdef/claude-local:local_1";
        let first = json!({ "id": "source-1:claude-desktop-code:local_1", "reference": full,
            "compactReference": "asb:0a1b/made0000", "canMessage": true });
        let other = json!({ "id": "other-row", "reference": "asb:1/x/y/z/w", "compactReference": "asb:0a1b/other00", "canMessage": true });
        let _ = with_rows(&world, json!([first, other]));
        let service = world.serve(None).await;
        let send = async |session: &str| {
            service.tool("a", "send_message", json!({ "session_id": session, "text": "Hello" })).await
        };
        for session in ["asb:0a1b/made0000", full] {
            assert!(!send(session).await.0);
            assert_eq!(
                routes(&world),
                [DASHBOARD, "/phone/v1/threads/source-1%3Aclaude-desktop-code%3Alocal_1/message"]
            );
        }
        // An unknown reference never reaches the message route, and the text does not say that the session cannot get messages.
        let (is_error, text) = send("asb:0a1b/zzzzzzzz").await;
        assert!(is_error);
        assert!(text.starts_with("No session on the board has the reference asb:0a1b/zzzzzzzz."), "{text}");
        assert_eq!(routes(&world), [DASHBOARD]);
        // A board row id goes straight to the message route.
        assert!(!send("other-row").await.0);
        assert_eq!(routes(&world), ["/phone/v1/threads/other-row/message"]);
        let mut twin = first.clone();
        twin["id"] = "twin".into();
        let _ = with_rows(&world, json!([first, other, twin]));
        assert!(send("asb:0a1b/made0000").await.1.starts_with("More than one session"));
    });
}

#[test]
fn board_summary_gives_only_a_closed_claude_desktop_app_row_the_app_not_started_reason() {
    let row = |id: &str, provider: &str, surface: &str, reason: &str, can_message: bool| json!({ "id": id, "provider": provider, "surface": surface, "messageReason": reason, "canMessage": can_message });
    let summary = summary(json!([
        row("app", "claude-desktop-code", "app", "not-live", false),
        row("cli", "claude-code-cli", "cli", "not-live", false),
        row("desktop-cli", "claude-desktop-code", "cli", "not-live", false),
        row("live", "claude-desktop-code", "app", "not-live", true),
        row("relay", "claude-desktop-code", "app", "relay", false),
    ]));
    assert_eq!(column(&summary, "message_reason"), ["app-not-started", "not-live", "not-live", "not-live", "relay"]);
}

#[test]
fn board_summary_caps_the_rows_and_survives_a_dashboard_without_rows() {
    let none = json!({ "needs": 0, "working": 0, "total": 0, "shown": 0, "sessions": [] });
    assert_eq!(summary_of(json!({}), 200), none);
    let many: Vec<_> = (0..5)
        .map(|index| json!({ "id": format!("row-{index}"), "state": "working", "updatedAtMs": index + 1 }))
        .collect();
    let capped = summary_of(json!({ "threads": many }), 2);
    assert_eq!((&capped["total"], &capped["shown"]), (&json!(5), &json!(2)));
    assert_eq!(column(&capped, "id"), ["row-4", "row-3"]);
    assert_eq!(capped["sessions"][0]["title"], "Untitled session");
    // A row without a time comes after the rows with one.
    let timed =
        summary(json!([{ "id": "none", "state": "idle" }, { "id": "old", "state": "idle", "updatedAtMs": 10 }]));
    assert_eq!(column(&timed, "id"), ["old", "none"]);
}

#[test]
fn board_summary_gives_each_row_its_short_asb_reference_else_the_full_one_so_an_ai_account_can_match_the_name_the_owner_uses()
 {
    let rows = summary(json!([
        { "id": "a", "state": "idle", "updatedAtMs": 3, "reference": "asb:1/full-a", "compactReference": "asb:1a2b/aaaa1111" },
        { "id": "b", "state": "idle", "updatedAtMs": 2, "reference": "asb:1/full-b" },
        { "id": "c", "state": "idle", "updatedAtMs": 1 }]));
    assert_eq!(column(&rows, "reference"), [json!("asb:1a2b/aaaa1111"), json!("asb:1/full-b"), Value::Null]);
    assert!(!rows["sessions"][2].as_object().unwrap().contains_key("reference"));
}

/// Finding 33: a row that works counts, also when it needs the user.
#[test]
fn a_working_row_with_a_need_counts_as_working_and_as_a_need() {
    let rows = summary(json!([{ "id": "a", "state": "working", "pending": true, "pendingSource": "user-question" }]));
    assert_eq!((&rows["needs"], &rows["working"]), (&json!(1), &json!(1)));
}

#[test]
fn label_from_title_makes_a_kebab_case_label_of_at_most_32_characters_that_no_other_label_has() {
    let label = |title: &str, taken: &[&str]| {
        label_from_title(title, &taken.iter().map(|label| (*label).to_owned()).collect::<Vec<_>>())
    };
    assert_eq!(label("GPT Personal", &[]), "gpt-personal");
    assert_eq!(label("GPT Personal", &["gpt-personal"]), "gpt-personal-2");
    assert_eq!(label("GPT Personal", &["gpt-personal", "gpt-personal-2"]), "gpt-personal-3");
    // Other characters are dropped, not turned into letters. Spaces and hyphens in a row are one hyphen.
    assert_eq!(label("Ünïcode!!", &[]), "ncode");
    assert_eq!(label("  Duet -- 2 / work  ", &[]), "duet-2-work");
    for title in ["!!", "Ü", "---", " "] {
        assert_eq!(label(title, &[]), "account");
    }
    assert_eq!(label("!!", &["account"]), "account-2");
    // A cut at 32 characters never leaves a hyphen at the end, with or without a number.
    let [a29, a31, x30, x32] = [("a", 29), ("a", 31), ("x", 30), ("x", 32)].map(|(letter, count)| letter.repeat(count));
    assert_eq!(label(&format!("{a31} {}", "b".repeat(8)), &[]), a31);
    assert_eq!(label(&"x".repeat(40), &[]), x32);
    assert_eq!(label(&"x".repeat(40), &[&x32]), format!("{x30}-2"));
    assert_eq!(label(&format!("{a29} bb"), &[&format!("{a29}-bb")]), format!("{a29}-2"));
}

#[test]
fn the_server_gives_a_client_10_s_for_the_headers_and_30_s_for_the_whole_request() {
    let ServerSettings { head_limit, request_limit, .. } = ServerSettings::CONNECTOR;
    assert_eq!([head_limit, request_limit], [10, 30].map(Duration::from_secs));
}

#[test]
fn board_lists_the_other_paired_accounts_by_label_with_title_and_app_name_and_no_secret() {
    limited(async {
        let world = World::new(three_accounts());
        let service = world.serve(None).await;
        let (_, text) = service.tool("a", "board", json!({})).await;
        assert_eq!(
            js::parse(&text).unwrap()["accounts"],
            json!([{ "label": "home", "title": "Home bot", "app": "AI account" }, { "label": "work", "title": "GPT work", "app": "ChatGPT" }])
        );
        let work = js::parse(&service.tool("c", "board", json!({})).await.1).unwrap();
        let labels: Vec<_> = work["accounts"].as_array().unwrap().iter().map(|account| &account["label"]).collect();
        assert_eq!(labels, ["default", "home"]);
        for word in ["secret", "token", "device", "fingerprint", "address", "port"] {
            assert!(!text.to_lowercase().contains(word), "{word}");
        }
        for letter in ["a", "b", "c"] {
            assert!(!text.to_lowercase().contains(&letter.repeat(12)));
        }
    });
}

#[test]
fn message_account_leaves_a_message_in_the_inbox_of_another_account_at_most_60_an_hour_to_each() {
    limited(async {
        let world = World::new(three_accounts());
        let service = world.serve(None).await;
        let send = async |letter: &str, account: Value, text: Value| {
            service.tool(letter, "message_account", json!({ "account": account, "text": text })).await
        };
        assert_eq!(
            send("a", "work".into(), "Please review the plan.".into()).await,
            (false, "Left message 1 in the inbox of GPT work (label work). It reads it at its next turn.".into())
        );
        let (_, inbox) = service.tool("c", "inbox", json!({})).await;
        assert!(inbox.starts_with("Inbox of GPT work (label work).\n\n#1 "), "{inbox}");
        assert!(inbox.ends_with("Z from default (Claude Duet account):\nPlease review the plan."), "{inbox}");
        assert_eq!(service.tool("a", "inbox", json!({})).await.1, "Inbox of default (label default).\n\nNo messages.");

        let bad = (true, "Give account (a label from accounts in board) and text.".to_owned());
        for arguments in [
            json!({}),
            json!({ "account": "work" }),
            json!({ "text": "Hi" }),
            json!({ "account": "work", "text": " " }),
            json!({ "account": 7, "text": "Hi" }),
            json!({ "account": "Work!", "text": "Hi" }),
        ] {
            assert_eq!(service.tool("a", "message_account", arguments).await, bad);
        }
        let unknown = "No AI account has the label \"nobody\". Call board and use a label from accounts.";
        assert_eq!(send("a", "nobody".into(), "Hi".into()).await, (true, unknown.into()));
        let own = "This is your own account. Use the label of another account.";
        assert_eq!(send("a", "default".into(), "Hi".into()).await, (true, own.into()));
        // The inbox checks the text: an error there is the tool error, and it does not use a slot of the limit.
        let long = send("a", "work".into(), "x".repeat(8001).into()).await.1;
        assert!(long.starts_with("Message text needs 1 to 8000 characters"), "{long}");

        // 60 in any 60 minutes to one account; other pairs have their own count.
        for index in 2..=60 {
            world.now.set(f64::from(index) * 30_000.0);
            assert!(!send("a", "work".into(), format!("Note {index}").into()).await.0);
        }
        let limit = "You sent 60 messages to work in the last hour. Wait before you send more.";
        assert_eq!(send("a", "work".into(), "Sixty-one".into()).await, (true, limit.into()));
        assert!(!send("a", "home".into(), "Hi".into()).await.0);
        assert!(!send("b", "work".into(), "Hi".into()).await.0);
        // The first send was at time 0: 60 minutes later its slot is free, and one send works again.
        world.now.set(3_600_000.0);
        assert!(!send("a", "work".into(), "Sixty-one".into()).await.0);
        assert!(send("a", "work".into(), "Sixty-two".into()).await.0);

        // A device that the owner revoked is refused before any queue.
        world.now.set(10_000_000.0);
        world.answer(|_| Ok((401, None)));
        world.asked.take();
        let (is_error, text) = send("a", "home".into(), "Late".into()).await;
        assert!(is_error && text.starts_with("This connector is not paired with ASB now."), "{text}");
        assert_eq!(routes(&world), ["/phone/v1/hello"]);
        world.answer(|_| ok(json!({})));
        assert!(!service.tool("b", "inbox", json!({})).await.1.contains("Late"));
    });
}

#[test]
fn the_connector_lists_one_mcp_event_and_without_an_events_file_it_refuses_a_subscription() {
    limited(async {
        let world = World::new(three_accounts());
        let service = world.serve(None).await;
        let both = json!({ "tools": {}, "events": {} });
        let client = json!({ "protocolVersion": "2025-06-18", "clientInfo": { "name": "openai-mcp", "version": "1" } });
        assert_eq!(service.rpc("a", "initialize", client).await["result"]["capabilities"], both);
        let listed = service.rpc("a", "events/list", json!({})).await["result"].clone();
        assert_eq!(listed["events"].as_array().unwrap().len(), 1);
        assert_eq!(listed["events"][0]["name"], "inbox.message");
        assert_eq!(listed["events"][0]["delivery"], json!(["webhook"]));
        assert_eq!(listed["events"][0]["payloadSchema"]["required"], json!(["from", "waiting"]));

        let modern = async |method: &str, mut params: Value| {
            params["_meta"] = json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28" });
            let body = json!({ "jsonrpc": "2.0", "id": 2, "method": method, "params": params });
            let headers = [("mcp-protocol-version", "2026-07-28"), ("mcp-method", method)];
            let reply = service.post("a", &headers, &js::stringify(&body)).await;
            (reply.status, reply.json())
        };
        assert_eq!(modern("server/discover", json!({})).await.1["result"]["capabilities"], both);
        let (status, list) = modern("events/list", json!({})).await;
        let expected =
            json!({ "resultType": "complete", "events": listed["events"], "ttlMs": 3_600_000, "cacheScope": "public" });
        assert_eq!((status, &list["result"]), (200, &expected));

        let subscribe = json!({ "name": "inbox.message", "delivery": { "mode": "webhook",
            "url": "https://connectors.api.openai.com/webhook/mcp-events/abc", "secret": format!("whsec_{}", "A".repeat(32)) } });
        let refused = json!({ "code": -32603, "message": "This connector does not deliver events." });
        assert_eq!(service.rpc("a", "events/subscribe", subscribe.clone()).await["error"], refused);
        let (status, reply) = modern("events/subscribe", subscribe).await;
        assert_eq!((status, &reply["error"]["code"]), (500, &json!(-32603)));
    });
}

#[test]
fn inbox_asks_the_gateway_first_a_2xx_lets_it_through_for_10_s_a_401_says_not_paired_anything_else_says_asb_cannot_check()
 {
    const CANNOT_CHECK: &str = "ASB is not running or cannot check this connector now. Try again.";
    limited(async {
        let world = World::new(three_accounts());
        let service = world.serve(None).await;
        let not_paired = |label: &str| {
            format!(
                "This connector is not paired with ASB now. On the PC, run: asb connector unpair --name {label}, then asb connector pair --name {label}."
            )
        };
        let inbox = async |letter: &str| service.tool(letter, "inbox", json!({})).await;
        let cannot_check = (true, CANNOT_CHECK.to_owned());
        // Anything but a 2xx or a 401 is "cannot check": an error reply, no answer, a bad status. A failure is never kept: a 2xx counts at once.
        for status in [500, 503, 429, 404, 403, 301, 199] {
            world.answer(move |_| Ok((status, None)));
            assert_eq!(inbox("a").await, cannot_check);
        }
        for error in [(UNREACHABLE, false), ("ASB did not answer in time.", true)] {
            world.answer(move |_| Err(error));
            assert_eq!(inbox("a").await, cannot_check);
        }
        world.answer(|_| reply(401, json!({ "error": "This phone is not paired with ASB." })));
        assert_eq!(inbox("a").await, (true, not_paired("default")));
        assert_eq!(service.tool("a", "ack_inbox", json!({})).await, (true, not_paired("default")));
        world.asked.take();
        world.answer(|_| Ok((204, None)));
        assert!(!inbox("a").await.0);
        // The check uses the lightest authenticated route with the token of the label.
        assert_eq!(*world.asked.borrow(), [("a".repeat(43), "/phone/v1/hello".into(), "GET", None)]);

        // 10 s from the check (here from time 0): the next call asks again, and then a 401 is the answer.
        world.answer(|_| Ok((401, None)));
        world.now.set(9_999.0);
        assert!(!inbox("a").await.0);
        assert_eq!(world.asked.borrow().len(), 1);
        world.now.set(10_000.0);
        assert_eq!(inbox("a").await, (true, not_paired("default")));
        // The other label has its own check and its own token.
        assert_eq!(inbox("b").await, (true, not_paired("home")));
        let tokens: Vec<_> = world.asked.take().into_iter().skip(1).map(|(token, ..)| token).collect();
        assert_eq!(tokens, ["a".repeat(43), "b".repeat(43)]);
        world.answer(|_| ok(json!({})));
        assert!(!inbox("b").await.0);
        world.answer(|_| Err((UNREACHABLE, false)));
        world.now.set(19_999.0);
        assert!(!inbox("b").await.0);
        assert_eq!(inbox("a").await, cannot_check);
        world.now.set(20_000.0);
        assert_eq!(inbox("b").await, cannot_check);
        // The other tools use the gateway themselves and are not asked first.
        world.asked.take();
        world.answer(|_| ok(json!({ "threads": [] })));
        assert!(!service.tool("a", "board", json!({})).await.0);
        assert_eq!(routes(&world), [DASHBOARD]);
    });
}

#[test]
fn a_clock_step_backward_does_not_drop_the_caller_that_just_sent() {
    limited(async {
        let world = World::new(three_accounts());
        world.now.set(1_000.0);
        let service = world.serve(None).await;
        let wrong = async |path: &str, caller: &str| {
            request(service.port, "POST", path, &[("x-forwarded-for", caller)], "{}").await.status
        };
        for number in 0..256 {
            wrong("/mcp/bad", &format!("10.0.0.{number}")).await;
        }
        world.now.set(1.0);
        wrong("/mcp/one", "new").await;
        wrong("/mcp/two", "other").await;
        for number in 0..19 {
            assert_eq!(wrong(&format!("/mcp/more-{number}"), "new").await, 404);
        }
        // The request that reaches 20 paths is still answered, and the next one is the cool-down.
        assert_eq!(wrong("/mcp/more-last", "new").await, 429, "the caller that just sent was dropped");
    });
}

#[test]
fn a_next_line_in_the_forwarded_address_is_another_caller() {
    limited(async {
        let world = World::new(three_accounts());
        let service = world.serve(None).await;
        for number in 0..20 {
            let headers = [("x-forwarded-for", "1.1.1.1\u{85}")];
            assert_eq!(request(service.port, "POST", &format!("/mcp/{number}"), &headers, "{}").await.status, 404);
        }
        let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        assert_eq!(service.post("a", &[("x-forwarded-for", "1.1.1.1")], ping).await.status, 200);
    });
}

/// Finding 3: what the 5 s timer did not save yet goes to the file at the end, and a label that is not paired any more does not.
#[test]
fn a_stop_saves_the_counts_that_wait_for_the_timer() {
    limited(async {
        let world = World::new(three_accounts());
        world.now.set(5_000.0);
        let service = world.serve(None).await;
        service.rpc("a", "ping", json!({})).await;
        service.rpc("c", "ping", json!({})).await;
        service.rpc("a", "ping", json!({})).await;
        assert!(!world.usage().exists());
        // One timer for all labels.
        assert_eq!(world.timers.count(5_000.0), 1);
        world.config.borrow_mut()["connectors"].as_object_mut().unwrap().remove("work");
        service.close().await;
        let saved = json!({ "schema": 1, "labels": { "default": { "lastRequestAtMs": 5_000, "requestCount": 2, "lastClient": null } } });
        assert_eq!(read_json(world.usage()), saved);
        assert!(world.timers.pending.borrow().is_empty());
        assert_eq!(world.usage_errors.get(), 0);
    });
}

/// Finding 2: the service tells that it cannot save the counts.
#[test]
fn a_usage_file_that_cannot_be_written_is_told() {
    limited(async {
        let world = World::new(three_accounts());
        std::fs::create_dir(world.usage()).unwrap();
        let service = world.serve(None).await;
        service.rpc("a", "ping", json!({})).await;
        world.timers.fire(5_000.0).await;
        until(|| world.usage_errors.get() == 1).await;
    });
}

/// Missing test half 2: 20 different wrong secrets in one minute block only that caller for 60 s, then expire;
/// repeating the same wrong path, non-`/mcp/` paths, local calls, and slow wrong tries do not block.
#[test]
fn twenty_different_wrong_secrets_in_one_minute_stop_the_caller_for_one_minute() {
    limited(async {
        let world = World::new(three_accounts());
        world.now.set(1_000_000.0);
        let service = world.serve(None).await;
        let list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let guess = |n: usize| format!("/mcp/{:A>43}", n);
        let send = async |caller: &str, path: &str| {
            let headers = if caller.is_empty() { vec![] } else { vec![("x-forwarded-for", caller)] };
            request(service.port, "POST", path, &headers, list).await
        };
        let valid = format!("/mcp/{}", secret("a"));
        // Same wrong path repeated, other paths (`/.well-known/*`), and local calls do not count.
        for number in 0..25 {
            assert_eq!(send("203.0.113.1", &guess(0)).await.status, 404);
            assert_eq!(send("203.0.113.1", &format!("/.well-known/{number}")).await.status, 404);
            assert_eq!(send("", &guess(number)).await.status, 404);
        }
        assert_eq!(send("203.0.113.1", &valid).await.status, 200);
        // 20 distinct wrong paths for the last forwarded address trigger a 60 s 429 block.
        for number in 0..20 {
            let header = format!("198.51.100.{number}, 203.0.113.2");
            assert_eq!(send(&header, &guess(number)).await.status, 404);
        }
        let stopped = send("203.0.113.2", &valid).await;
        assert_eq!(stopped.status, 429);
        assert!(stopped.text.to_ascii_lowercase().contains("retry-after: 60\r\n"), "{}", stopped.text);
        assert_eq!(send("203.0.113.1", &valid).await.status, 200);
        assert_eq!(send("", &valid).await.status, 200);
        // After one minute, the blocked caller is allowed again.
        world.now.set(world.now.get() + 60_001.0);
        assert_eq!(send("203.0.113.2", &valid).await.status, 200);
        // Slow wrong tries spaced 4 s apart never accumulate 20 within one minute.
        for number in 0..30 {
            assert_eq!(send("203.0.113.3", &guess(number)).await.status, 404);
            world.now.set(world.now.get() + 4_000.0);
        }
        assert_eq!(send("203.0.113.3", &valid).await.status, 200);
    });
}

/// `ack_inbox` rejects `'1'`, `null`, and `2^53` as `through`, and accepts `2^53 - 1`.
#[test]
fn ack_inbox_rejects_string_null_and_two_to_the_53() {
    limited(async {
        let world = World::new(three_accounts());
        world.now.set(js::now_ms() as f64);
        world.answer(|_| ok(json!({})));
        world.queue("default", "peer", "hello");
        let service = world.serve(None).await;
        let expected = (true, "through must be a safe integer of 0 or more.".to_owned());
        assert_eq!(service.tool("a", "ack_inbox", json!({ "through": "1" })).await, expected);
        assert_eq!(service.tool("a", "ack_inbox", json!({ "through": null })).await, expected);
        assert_eq!(service.tool("a", "ack_inbox", json!({ "through": 9_007_199_254_740_992_u64 })).await, expected);
        let ok_reply = service.tool("a", "ack_inbox", json!({ "through": 9_007_199_254_740_991_u64 })).await;
        assert_eq!(ok_reply, (false, "Removed 1 message(s). 0 message(s) wait.".to_owned()));
    });
}

#[test]
fn a_request_from_another_origin_or_with_headers_that_do_not_match_its_body_runs_no_tool() {
    limited(async {
        const META: &str = "io.modelcontextprotocol/protocolVersion";
        let world = World::new(three_accounts());
        let service = world.serve(None).await;
        let call = |version: &str| {
            let params = json!({ "name": "board", "arguments": {}, "_meta": { META: version } });
            js::stringify(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params }))
        };
        let (new, old) = (call("2026-07-28"), call("2020-01-01"));
        let version = ("mcp-protocol-version", "2026-07-28");
        let (method, name) = (("mcp-method", "tools/call"), ("mcp-name", "board"));
        let large = " ".repeat(256 * 1024 + 1);
        for (headers, body, status) in [
            (vec![("origin", "https://evil.example"), version, method, name], &new, 403),
            (vec![("origin", "https://claude.ai.evil.example"), version, method, name], &new, 403),
            (vec![method, name], &new, 400),
            (vec![version, name], &new, 400),
            (vec![version, method, ("mcp-name", "inbox")], &new, 400),
            (vec![("mcp-protocol-version", "2020-01-01"), method, name], &old, 400),
            (vec![], &large, 413),
        ] {
            assert_eq!(service.post("a", &headers, body).await.status, status, "{headers:?}");
            assert!(routes(&world).is_empty(), "{headers:?}");
        }
        for origin in ["https://claude.ai", "https://claude.com", ""] {
            let headers = [("origin", origin), version, method, name];
            assert_eq!(service.post("a", &headers, &new).await.status, 200, "{origin}");
        }
        service.close().await;
    });
}
