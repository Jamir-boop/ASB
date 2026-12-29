//! `phone-messages.test.mjs`: the message route, its limits, and the notes of the dropped messages. The fields of the rows have their tests with the scan.

use super::*;

const NOT_LIVE: &str = "Open the session on the PC to send a message.";
const NOT_ROW: &str = "This session cannot get messages from the phone.";
const NO_RELAY: &str = "Cannot send now: the ASB message relay is not running on the PC.";
const TOO_MANY: &str = "Too many messages. Try again in a minute.";
const TOO_LONG: &str = "The message is too long.";
const NO_FORM: &str = "agy shows no answer form. Answer or press Esc in the agy window on the PC.";
const QUESTION_OPEN: &str = "agy waits for an answer to its question. Answer it first.";
const LINE: &str =
    "[Sent from the connector account Duet 2 (Claude Duet) through ASB. It is an AI account, not the owner.]";
const INBOX: &str = " When you reply, also leave a response for this account in its ASB inbox.]";

pub(super) fn message(id: &str, text: &str) -> Value {
    json!({ "messageId": id.repeat(32 / id.len()), "text": text })
}

pub(super) fn numbered(number: usize) -> Value {
    json!({ "messageId": format!("{number:032x}"), "text": "Hello from the phone." })
}

pub(super) fn hello(id: &str) -> Value {
    message(id, "Hello from the phone.")
}

pub(super) fn row_of(provider: &str) -> Value {
    json!({ "id": "one", "provider": provider, "surface": "cli", "title": "Made up", "reference": "asb:1/made-up/one" })
}

pub(super) fn desktop() -> Value {
    json!([
        { "id": "local:1", "provider": "claude-desktop-code", "surface": "app", "reference": "asb:1/made-up/one" },
        { "id": "local:2", "provider": "claude-desktop-code", "surface": "app", "reference": "asb:1/made-up/two" },
    ])
}

async fn start(threads: Value) -> Engine {
    let engine = setup("phone relay bind", threads).start().await;
    engine.fakes.turn("message", true);
    engine.fakes.turn("sendText", true);
    engine
}

pub(super) fn device(id: &str, name: &str) -> [(&'static str, String); 2] {
    let name = name.replace(' ', "%20").replace('(', "%28").replace(')', "%29");
    [("x-asb-phone-device-id", id.to_owned()), ("x-asb-phone-device-name", name)]
}

/// A write of the relay.
pub(super) struct Frame {
    pub message_id: String,
    pub sender: Value,
    pub message: Value,
    pub input: String,
}

pub(super) fn ok(answer: &Answer) {
    assert_eq!((answer.status, answer.json()), (200, json!({ "sent": true })));
}

impl Engine {
    pub(super) async fn say(&self, row: &str, body: &Value) -> Answer {
        self.post(&format!("/api/threads/{row}/message"), body).await
    }

    pub(super) async fn say_as(&self, row: &str, body: &Value, device: &[(&'static str, String); 2]) -> Answer {
        let headers = device.each_ref().map(|(name, value)| (*name, &**value));
        self.post_with(&format!("/api/threads/{row}/message"), &js::stringify(body), &headers).await
    }

    pub(super) fn count_of(&self, name: &str) -> usize {
        self.fakes.calls.borrow().iter().filter(|call| call[0] == name).count()
    }

    /// The writes since the last call.
    pub(super) fn frames(&self) -> Vec<Frame> {
        let calls = self.calls().into_iter().filter(|call| call[0] == "deliver");
        let read = |text: &Value| js::parse(str(text)).unwrap();
        calls
            .map(|call| Frame {
                message_id: str(&call[1]).to_owned(),
                sender: read(&call[2]),
                message: read(&call[3]),
                input: str(&read(&call[4])).to_owned(),
            })
            .collect()
    }

    pub(super) fn reply_to(&self, name: &str, reply: Value) {
        self.fakes.replies.borrow_mut().insert(name.to_owned(), reply);
    }
}

#[test]
fn an_agy_row_takes_a_message_and_the_route_checks_the_native_prompt_size() {
    run(async {
        for provider in ["antigravity", "mcode"] {
            let engine = start(json!([row_of(provider)])).await;
            ok(&engine.say("one", &hello("a")).await);
            assert_eq!(engine.frames()[0].message["text"], "Hello from the phone.");
            ok(&engine.say("one", &message("b", &"\u{1fa81}".repeat(4000))).await);
            ok(&engine.say("one", &message("d", &vec!["x"; 60].join("\n"))).await);
            for text in ["\u{1fa81}".repeat(4001), vec!["x"; 61].join("\n")] {
                assert_eq!(engine.say("one", &message("c", &text)).await.error(), (413, TOO_LONG.to_owned()));
            }
            assert_eq!(engine.frames().len(), 2);
            // As in 1.26.0, the check of the typed text gives this reply for a control character after 0x7f.
            assert_eq!(engine.say("one", &message("e", "a\u{85}b")).await.error(), (413, TOO_LONG.to_owned()));
        }
        ok(&start(desktop()).await.say("local:1", &message("e", "a\u{85}b")).await);
    });
}

#[test]
fn a_local_agy_row_with_an_open_question_refuses_a_message_before_any_mark_rate_count_bind_or_relay_call() {
    run(async {
        let with = |id: &str, fields: Value| {
            let mut row = row_of("antigravity");
            row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            row["id"] = id.into();
            row
        };
        let engine = start(json!([
            with("open", json!({ "questionPending": true })),
            with("no-form", json!({ "questionPending": true, "questionUnavailable": NO_FORM })),
            with("idle", json!({})),
        ]))
        .await;
        // More than the 20 messages a minute of a device.
        for number in 0..21 {
            let body = numbered(number);
            assert_eq!(engine.say("open", &body).await.error(), (409, QUESTION_OPEN.to_owned()));
            assert_eq!(engine.say("no-form", &body).await.error(), (409, NO_FORM.to_owned()));
        }
        assert_eq!(engine.say("open", &numbered(0)).await.error(), (409, QUESTION_OPEN.to_owned()));
        assert_eq!(engine.calls(), NONE);
        ok(&engine.say("idle", &numbered(0)).await);
        assert_eq!((engine.count_of("bind"), engine.count_of("deliver")), (1, 1));
    });
}

#[test]
fn local_agy_drops_use_exact_message_ids_change_the_text_dashboard_etag_and_expire() {
    run(async {
        let engine = start(json!([row_of("antigravity")])).await;
        let dashboard = async |tag: &str| engine.get_with("/api/dashboard?text=1", &[("if-none-match", tag)]).await;
        let receipt = async |id: &str| {
            let body = json!({ "drop": id, "reason": "expired-in-mailbox" });
            assert_eq!(engine.post("/api/relay/receipt", &body).await.status, 202);
        };
        let notes = |answer: &Answer| answer.json()["threads"][0]["undelivered"].clone();
        let first = dashboard("").await;
        let first_tag = first.header("etag").unwrap();
        assert_eq!(notes(&first), Value::Null);
        for number in 0..6 {
            let text = format!("{number} {}word-that-does-not-fit", "abcdefghij ".repeat(5));
            ok(&engine.say("one", &message(&number.to_string(), &text)).await);
        }
        let sent: Vec<String> = engine.frames().into_iter().map(|frame| frame.message_id).collect();
        receipt("99999999-9999-4999-8999-999999999999").await;
        assert_eq!(dashboard(first_tag).await.status, 304);
        engine.clock.add(60 * 60_000);
        let oldest = engine.clock.now();
        for id in &sent {
            receipt(id).await;
            engine.clock.add(1);
        }
        // A second receipt adds no other note.
        receipt(&sent[2]).await;
        let changed = dashboard(first_tag).await;
        let tag = changed.header("etag").unwrap();
        assert_eq!(changed.status, 200);
        let preview = |number: i64| format!("{number} {}...", "abcdefghij ".repeat(5).trim_end());
        let note = |number: i64| json!({ "atMs": oldest + number, "reason": "expired-in-mailbox", "preview": preview(number) });
        assert_eq!(notes(&changed), json!([5, 4, 3, 2, 1].map(note)));
        assert_eq!(dashboard(tag).await.status, 304);
        assert_eq!(notes(&engine.get("/api/dashboard").await), Value::Null);
        engine.fakes.turn("sendText", false);
        let hidden = dashboard(tag).await;
        assert_eq!((hidden.status, notes(&hidden)), (200, Value::Null));
        engine.fakes.turn("sendText", true);
        assert_eq!(dashboard(tag).await.status, 304);
        engine.clock.add(oldest + 1 + 24 * 60 * 60_000 - engine.clock.now());
        let expired = dashboard(tag).await;
        assert_eq!((expired.status, notes(&expired).as_array().unwrap().len()), (200, 4));
        engine.clock.add(4);
        let empty = dashboard(tag).await;
        assert_eq!((empty.status, notes(&empty)), (200, Value::Null));
    });
}

#[test]
fn the_message_route_runs_the_contract_replies_in_order_and_sends_one_frame_with_the_exact_text() {
    run(async {
        let engine = start(desktop()).await;
        engine.fakes.turn("message", false);
        assert_eq!(engine.say("local:1", &hello("a")).await.error(), (404, "Route is not available.".to_owned()));
        engine.fakes.turn("message", true);
        for body in [
            json!({}),
            json!({ "messageId": "a".repeat(32) }),
            message("A", "x"),
            json!({ "messageId": "a".repeat(31), "text": "x" }),
            json!({ "messageId": "a".repeat(32), "text": "x", "extra": 1 }),
            json!({ "messageId": 1, "text": "x" }),
            message("a", ""),
            message("a", "   "),
            message("a", "bell\u{7}"),
            message("a", "esc\u{1b}[31m"),
            json!({ "messageId": "a".repeat(32), "text": 1 }),
            json!([]),
            json!("null"),
            json!("{"),
        ] {
            assert_eq!(engine.say("local:1", &body).await.error(), (400, "Invalid message.".to_owned()), "{body}");
        }
        assert_eq!(engine.say("m:0123456789abcdef:x", &hello("b")).await.error(), (409, NOT_ROW.to_owned()));
        assert_eq!(engine.calls(), NONE);
        ok(&engine.say("local:1", &hello("a")).await);
        let frame = engine.frames().remove(0);
        let sender = json!({
            "machineId": "fedcba9876543210", "sessionId": "759040e7-9201-496c-8ce6-949af99ac498", "name": "user", "mode": "unknown", "agent": "phone",
        });
        assert_eq!(frame.sender, sender);
        assert_eq!(
            frame.message,
            json!({ "msgId": frame.message_id, "text": "Hello from the phone.", "hopChain": [] })
        );
        assert_eq!(frame.input, "Hello from the phone.");
        ok(&engine.say("local:1", &message("c", "line one\r\nline\ttwo\rline three")).await);
        assert_eq!(engine.frames()[0].input, "line one\nline\ttwo\nline three");
    });
}

#[test]
fn the_message_route_accepts_12000_code_points_after_trim_and_rejects_12001() {
    run(async {
        let engine = start(desktop()).await;
        let max = "\u{1fa81}".repeat(12_000);
        let too_long = engine.say("local:1", &message("a", &format!("  {max}\u{1fa81}  "))).await;
        assert_eq!(too_long.error(), (413, TOO_LONG.to_owned()));
        ok(&engine.say("local:1", &message("a", &format!("  {max}  "))).await);
        assert_eq!(engine.frames()[0].input, max);
    });
}

#[test]
fn the_stored_200_for_a_repeated_message_id_sends_no_second_frame_and_two_concurrent_posts_give_one_relay_call() {
    run(async {
        let engine = start(desktop()).await;
        for _ in 0..2 {
            ok(&engine.say("local:1", &hello("a")).await);
        }
        assert_eq!(engine.frames().len(), 1);
        engine.fakes.hold("deliver");
        let body = hello("d");
        let (first, second) = tokio::join!(engine.say("local:1", &body), async {
            until("write", || engine.count_of("deliver") == 1).await;
            let second = engine.say("local:1", &body).await;
            engine.fakes.release("deliver");
            second
        });
        ok(&first);
        assert_eq!(second.error(), (409, "This message is being sent.".to_owned()));
        assert_eq!(engine.frames().len(), 1);
        // The list is by row and message ID.
        ok(&engine.say("local:2", &hello("a")).await);
        assert_eq!(engine.frames().len(), 1);
    });
}

#[test]
fn each_device_can_send_20_messages_in_a_sliding_60_s_window() {
    run(async {
        let engine = start(desktop()).await;
        let say = async |body: Value| engine.say("local:1", &body).await;
        ok(&say(hello("a")).await);
        engine.clock.add(1_000);
        for number in 0..19 {
            ok(&say(numbered(number)).await);
        }
        assert_eq!(say(hello("f")).await.error(), (429, TOO_MANY.to_owned()));
        // The retry of a message that went out gets its reply also at the limit.
        ok(&say(hello("a")).await);
        assert_eq!(engine.frames().len(), 20);
        ok(&engine.say_as("local:1", &hello("e"), &device(services::DEVICE, "Pixel")).await);
        engine.clock.add(58_999);
        assert_eq!(say(hello("f")).await.status, 429);
        engine.clock.add(1);
        ok(&say(hello("f")).await);
        assert_eq!(say(hello("b")).await.status, 429);
        assert_eq!(engine.frames().len(), 2);
    });
}

#[test]
fn messages_from_two_busy_phones_can_retry_for_10_minutes() {
    run(async {
        let engine = start(desktop()).await;
        let phones = ["a1b2c3d4e5f6", "b1b2c3d4e5f6"].map(|id| device(id, "Pixel"));
        let mut number = 0;
        for minute in 0..=6 {
            for phone in &phones {
                for _ in 0..if minute == 6 { 10 } else { 20 } {
                    ok(&engine.say_as("local:1", &numbered(number), phone).await);
                    number += 1;
                }
            }
            engine.clock.add(60_000);
        }
        assert_eq!(engine.frames().len(), 260);
        engine.clock.add(3 * 60_000 - 1);
        ok(&engine.say_as("local:1", &numbered(0), &phones[0]).await);
        assert_eq!(engine.frames().len(), 0);
        engine.clock.add(1);
        ok(&engine.say_as("local:1", &numbered(0), &phones[0]).await);
        assert_eq!(engine.frames().len(), 1);
    });
}

#[test]
fn concurrent_binds_can_use_only_the_remaining_device_slot() {
    run(async {
        let engine = start(desktop()).await;
        for number in 0..19 {
            ok(&engine.say("local:1", &numbered(number)).await);
        }
        engine.frames();
        engine.fakes.hold("bind");
        let bodies = [hello("a"), hello("b")];
        let (first, second, ()) =
            tokio::join!(engine.say("local:1", &bodies[0]), engine.say("local:1", &bodies[1]), async {
                until("binds", || engine.count_of("bind") == 2).await;
                engine.fakes.release("bind");
            });
        let (sent, refused) = if first.status == 200 { (first, second) } else { (second, first) };
        ok(&sent);
        assert_eq!(refused.error(), (429, TOO_MANY.to_owned()));
        assert_eq!(engine.frames().len(), 1);
    });
}

#[test]
fn the_409_replies_for_no_live_inbox_and_no_relay_and_the_not_sent_mappings() {
    run(async {
        let engine = start(desktop()).await;
        let body = hello("1");
        let ambiguous = "Two session lists on this PC name this session. ASB cannot tell which one gets the message.";
        for (code, error) in [("not-live", NOT_LIVE), ("ambiguous-source", ambiguous)] {
            engine.reply_to("bind", json!({ "ok": false, "code": code }));
            for _ in 0..2 {
                assert_eq!(engine.say("local:1", &body).await.error(), (409, error.to_owned()));
            }
        }
        engine.fakes.replies.borrow_mut().clear();
        engine.fakes.turn("running", false);
        assert_eq!(engine.say("local:1", &body).await.error(), (409, NO_RELAY.to_owned()));
        engine.fakes.turn("running", true);
        assert_eq!(engine.frames().len(), 0);
        let no_input = "This session cannot take typing from the phone. Send it on the PC. Run the session in kitty or tmux to send from the phone.";
        for (id, reason, status, error) in [
            ("1", "target-unavailable", 409, NOT_LIVE),
            ("2", "native-unavailable", 409, no_input),
            ("3", "target-changed", 409, NOT_LIVE),
            ("4", "rate-limited", 429, TOO_MANY),
            ("5", "binding-expired", 409, "Cannot send now. Try again on the PC."),
            ("6", "relay-unavailable", 409, NO_RELAY),
        ] {
            engine.reply_to("deliver", json!({ "outcome": "not-sent", "reason": reason }));
            let refused = engine.say("local:1", &hello(id)).await;
            assert_eq!(refused.error(), (status, error.to_owned()), "{reason}");
            // The mark is away, so a retry goes out.
            engine.fakes.replies.borrow_mut().clear();
            ok(&engine.say("local:1", &hello(id)).await);
            assert_eq!(engine.frames().len(), 2);
        }
        // The text can be out, so a retry gets the kept reply.
        engine.reply_to("deliver", json!({ "outcome": "unknown" }));
        for _ in 0..2 {
            ok(&engine.say("local:1", &hello("7")).await);
        }
        assert_eq!(engine.frames().len(), 1);
    });
}

#[test]
fn a_known_not_sent_or_relay_refusal_refunds_the_device_slot() {
    run(async {
        let start = setup("phone relay bind", desktop());
        let engine = start.start_with(|_, options| options.platform = Platform::Windows).await;
        engine.fakes.turn("message", true);
        for number in 0..19 {
            ok(&engine.say("local:1", &numbered(number)).await);
        }
        engine.reply_to("deliver", json!({ "outcome": "not-sent", "reason": "native-unavailable" }));
        let error = "This session cannot take typing from the phone. Send it on the PC.";
        assert_eq!(engine.say("local:1", &hello("a")).await.error(), (409, error.to_owned()));
        engine.fakes.replies.borrow_mut().clear();
        for status in [400, 401, 404] {
            engine.fakes.fail("deliver", status, "Relay refused the request.");
            assert_eq!(engine.say("local:1", &hello("a")).await.error(), (409, NO_RELAY.to_owned()));
        }
        engine.fakes.faults.replace(json!({}));
        ok(&engine.say("local:1", &hello("a")).await);
        assert_eq!(engine.say("local:1", &hello("b")).await.status, 429);
        assert_eq!(engine.frames().len(), 24);
    });
}

/// The relay refuses a message whose ID is not the one of its binding.
#[test]
fn the_binding_and_the_message_have_one_id() {
    run(async {
        let engine = start(desktop()).await;
        ok(&engine.say("local:1", &hello("a")).await);
        let bind = engine.fakes.calls.borrow().iter().find(|call| call[0] == "bind").cloned().unwrap();
        let frame = engine.frames().remove(0);
        assert_eq!(bind, json!(["bind", "asb:1/made-up/one", frame.message_id, 10_000]));
        assert_eq!(frame.message["msgId"], json!(frame.message_id));
    });
}

#[test]
fn a_claude_code_cli_row_takes_a_phone_message_through_the_same_route() {
    run(async {
        let row = |id: &str, chat: bool| {
            let mut row = row_of("claude-desktop-code");
            row["id"] = id.into();
            row["chat"] = chat.into();
            row
        };
        let engine = start(json!([row("cli", true), row("no-reader", false)])).await;
        ok(&engine.say("cli", &hello("a")).await);
        let frame = engine.frames().remove(0);
        assert_eq!((str(&frame.message["text"]), &*frame.input), ("Hello from the phone.", "Hello from the phone."));
        engine.reply_to("bind", json!({ "ok": false, "code": "not-live" }));
        assert_eq!(engine.say("cli", &hello("b")).await.error(), (409, NOT_LIVE.to_owned()));
        assert_eq!(engine.say("no-reader", &hello("c")).await.error(), (409, NOT_ROW.to_owned()));
        assert_eq!(engine.frames().len(), 0);
    });
}

#[test]
fn a_pi_row_takes_a_phone_message_the_phone_text_stays_plain_and_connector_attribution_moves_to_the_end() {
    run(async {
        let engine = start(json!([row_of("pi")])).await;
        ok(&engine.say("one", &hello("a")).await);
        let connector = device("connector-1", "Claude connector (duet-2)");
        ok(&engine.say_as("one", &message("b", "Run the tests."), &connector).await);
        let frames = engine.frames();
        let names: Vec<&Value> = frames.iter().map(|frame| &frame.sender["name"]).collect();
        assert_eq!(names, ["user", "Claude connector (duet-2)"]);
        let line = format!(
            "Run the tests.\n[Sent from the connector account Claude connector (duet-2) through ASB. It is an AI account, not the owner.{INBOX}"
        );
        for (frame, text) in frames.iter().zip(["Hello from the phone.", &*line]) {
            assert_eq!((str(&frame.message["text"]), &*frame.input), (text, text));
        }
        engine.reply_to("bind", json!({ "ok": false, "code": "not-live" }));
        assert_eq!(engine.say("one", &hello("c")).await.error(), (409, NOT_LIVE.to_owned()));
    });
}

#[test]
fn a_connector_device_moves_ai_account_attribution_to_the_end_and_never_sends_the_owner_phone_line() {
    run(async {
        let engine = start(desktop()).await;
        let old_line = message("a", &format!("{LINE}\nRun the tests."));
        let own_line = |name: &str| {
            format!("[Sent from the connector account {name} through ASB. It is an AI account, not the owner.{INBOX}")
        };
        for (name, body, wanted) in [
            // The old line keeps its account.
            ("Claude connector (duet-2)", old_line, format!("Run the tests.\n{}{INBOX}", &LINE[..LINE.len() - 1])),
            (
                "Claude connector",
                message("b", "Run the tests."),
                format!("Run the tests.\n{}", own_line("Claude connector")),
            ),
            (
                "Claude connector (gpt-personal-2)",
                message("d", "From ChatGPT."),
                format!("From ChatGPT.\n{}", own_line("Claude connector (gpt-personal-2)")),
            ),
            ("Pixel", hello("c"), "Hello from the phone.".to_owned()),
        ] {
            ok(&engine.say_as("local:1", &body, &device("connector-1", name)).await);
            let frame = engine.frames().remove(0);
            assert_eq!((str(&frame.message["text"]), &frame.input), (&*wanted, &wanted));
            assert!(!wanted.contains("owner's phone"));
        }
    });
}

/// `codex-chat-wiring.test.mjs` 202 and `opencode-chat.test.mjs` 257.
#[test]
fn a_phone_message_to_a_bridge_row_sends_one_frame_and_keeps_the_not_sent_mapping() {
    run(async {
        for provider in ["opencode", "codex"] {
            let engine = start(json!([row_of(provider)])).await;
            engine.reply_to("deliver", json!({"outcome":"unknown"}));
            ok(&engine.say("one", &hello("a")).await);
            let frames = engine.frames();
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].message["text"], "Hello from the phone.");
            engine.reply_to("deliver", json!({"outcome":"not-sent", "reason":"target-changed"}));
            assert_eq!(engine.say("one", &message("b", "Again.")).await.error(), (409, NOT_LIVE.to_owned()));
        }
    });
}
