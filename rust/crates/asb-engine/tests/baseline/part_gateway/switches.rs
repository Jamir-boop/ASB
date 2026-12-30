//! The switches for answers, approvals, and messages.

use super::*;
use asb_core::local_http::DEFAULT_BODY_LIMIT;

/// The switch events in their order.
#[derive(Default)]
struct Heard(RefCell<Vec<(&'static str, bool)>>);

impl Heard {
    fn of(&self, name: &str) -> Vec<bool> {
        self.0.borrow().iter().filter(|(own, _)| *own == name).map(|(_, is_on)| *is_on).collect()
    }
}

impl PhoneEvents for Heard {
    fn answer(&self, is_on: bool) {
        self.0.borrow_mut().push(("answer", is_on));
    }
    fn approve(&self, is_on: bool) {
        self.0.borrow_mut().push(("approve", is_on));
    }
    fn message(&self, is_on: bool) {
        self.0.borrow_mut().push(("message", is_on));
    }
}

/// A gateway whose file has no switch.
async fn all_off() -> (Fixture, Rc<Heard>, String) {
    let heard = Rc::new(Heard::default());
    let events = heard.clone();
    let change = Box::new(|options: &mut GatewayOptions| options.events = events);
    let f = fixture(Setup { saved_off: true, change, ..Setup::default() }).await;
    let token = f.token().await;
    (f, heard, token)
}

const ANSWER: &str = "/phone/v1/threads/x/answer";

fn request_id() -> String {
    "a".repeat(32)
}

fn an_answer() -> Value {
    json!({ "requestId": request_id(), "answers": [{ "selected": ["A"] }] })
}

#[test]
fn the_answer_switch_saves_independently_and_gates_its_route() {
    local(async {
        let (f, heard, token) = all_off().await;
        let id = request_id();
        assert!(!f.gateway.status().await.unwrap().answer && !f.gateway.answer_ready());
        assert_eq!(f.hello(&token).await["answer"], json!(false));
        // Off: no route, nothing proxied.
        assert_eq!(f.post_json(ANSWER, &token, an_answer()).await.both(), no_route());
        // Saving answer: true works even while sendText is off; the route activates once sendText is on.
        assert_eq!(f.refused(json!({ "answer": 1 })).await, (400, "Invalid phone settings.".into()));
        assert_eq!(read_json(&f.store.settings)["answer"], json!(false));
        let saved_only = f.save(json!({ "answer": true })).await.unwrap();
        assert!(saved_only.answer && !saved_only.send_text && !f.gateway.answer_ready());
        assert_eq!(read_json(&f.store.settings)["answer"], json!(true));
        let on = f.save(json!({ "sendText": true })).await.unwrap();
        assert!(on.answer && on.send_text && on.running && f.gateway.answer_ready());
        assert_eq!(heard.of("answer"), [true]);
        assert_eq!(read_json(&f.store.settings)["answer"], json!(true));
        assert_eq!(f.hello(&token).await["answer"], json!(true));
        assert_eq!(f.post_json(ANSWER, &token, an_answer()).await.status, 200);
        let seen = f.seen().remove(0);
        assert_eq!((&*seen.url, seen.text()), ("/api/threads/x/answer", an_answer().to_string()));
        // The body shape is checked here.
        let answers = |answers: Value| json!({ "requestId": id, "answers": answers });
        for body in [
            json!({}),
            json!({ "requestId": id }),
            json!({ "answers": [{ "selected": ["A"] }] }),
            json!({ "requestId": id, "answers": [{ "selected": ["A"] }], "extra": 1 }),
            json!({ "requestId": "A".repeat(32), "answers": [{ "selected": ["A"] }] }),
            json!({ "requestId": "a".repeat(31), "answers": [{ "selected": ["A"] }] }),
            json!({ "requestId": 1, "answers": [{ "selected": ["A"] }] }),
            answers(json!([])),
            answers(json!(vec![json!({ "selected": [] }); 5])),
            answers(json!({})),
            answers(json!([null])),
            answers(json!([{}])),
            answers(json!([{ "selected": "A" }])),
            answers(json!([{ "selected": ["A"], "extra": 1 }])),
            answers(json!([{ "selected": ["A"], "other": 1 }])),
            answers(json!([{ "selected": vec!["A"; 9] }])),
            answers(json!([{ "selected": [""] }])),
            answers(json!([{ "selected": ["l".repeat(201)] }])),
            answers(json!([{ "selected": [1] }])),
            json!([]),
            json!("{"),
            Value::Null,
        ] {
            assert_eq!(f.post_json(ANSWER, &token, body.clone()).await.both(), error(400, "Invalid answer."), "{body}");
        }
        assert_eq!(f.post(ANSWER, &token, "{").await.both(), error(400, "Invalid answer."));
        assert_eq!(f.post(ANSWER, &token, vec![b'x'; DEFAULT_BODY_LIMIT + 1]).await.status, 413);
        assert_eq!(f.get(ANSWER, &token).await.status, 405);
        assert!(f.seen().is_empty());
        // The upper limits pass: four answers, each with eight labels and 2,000 non-ASCII characters of typed text.
        let whole = json!({ "selected": vec!["l".repeat(200); 8], "other": "é".repeat(2000) });
        let big = answers(json!(vec![whole; 4]));
        assert_eq!(f.post_json(ANSWER, &token, big.clone()).await.status, 200);
        assert_eq!(f.seen()[0].text(), big.to_string());
        // The wait routes are never reachable, like every /api/agent route.
        for path in [
            "/phone/v1/agent/claude-wait",
            "/api/agent/claude-wait",
            "/phone/v1/threads/x/claude-wait",
            "/api/agent/wait",
            "/phone/v1/agent/wait",
            "/phone/v1/threads/x/wait",
        ] {
            assert_eq!(f.post_json(path, &token, json!({})).await.status, 404, "{path}");
            assert_eq!(f.post_json(&format!("{path}/{id}"), &token, json!({})).await.status, 404, "{path}");
        }
        // An unchanged save fires nothing; sendText false pauses answer_ready without wiping the saved answer switch.
        f.save(json!({ "sendText": true, "answer": true })).await.unwrap();
        assert_eq!(heard.of("answer"), [true]);
        let off = f.save(json!({ "sendText": false })).await.unwrap();
        assert!(off.answer && !off.send_text && !f.gateway.answer_ready());
        assert_eq!(heard.of("answer"), [true, false]);
        assert_eq!(read_json(&f.store.settings)["answer"], json!(true));
        assert_eq!(f.post_json(ANSWER, &token, an_answer()).await.status, 404);
        // Each saved condition: answer off, then phone access off.
        f.save(json!({ "sendText": true, "answer": true })).await.unwrap();
        f.save(json!({ "answer": false })).await.unwrap();
        assert_eq!(read_json(&f.store.settings)["answer"], json!(false));
        assert_eq!((f.gateway.answer_ready(), heard.of("answer")), (false, vec![true, false, true, false]));
        f.save(json!({ "answer": true })).await.unwrap();
        f.save(json!({ "enabled": false })).await.unwrap();
        assert_eq!((f.gateway.answer_ready(), heard.of("answer").len()), (false, 6));
        // Saved on, but no listener (no selected address on this PC): not ready, and no saved change.
        f.enable(json!({})).await;
        assert!(f.gateway.answer_ready());
        f.gateway.stop().await.unwrap();
        assert!(!f.gateway.answer_ready());
        assert_eq!(heard.of("answer"), [true, false, true, false, true, false, true]);
    });
}

#[test]
fn the_approve_switch_saves_independently_and_gates_the_decision_body() {
    local(async {
        let (f, heard, token) = all_off().await;
        let id = request_id();
        let ready = || (f.gateway.answer_ready(), f.gateway.approve_ready());
        assert_eq!(f.hello(&token).await["approve"], json!(false));
        assert_eq!((f.gateway.status().await.unwrap().approve, ready()), (false, (false, false)));
        assert_eq!(f.refused(json!({ "approve": 1 })).await, (400, "Invalid phone settings.".into()));
        // Saving approve: true works even while sendText and answer are off, then turning it back off before testing combinations.
        let saved_only = f.save(json!({ "approve": true })).await.unwrap();
        assert!((saved_only.approve, ready()) == (true, (false, false)));
        f.save(json!({ "approve": false })).await.unwrap();
        // Each switch combination for both bodies: off, text only, text and answers, all three.
        let allow = || json!({ "requestId": id, "decision": "allow" });
        for (change, wanted) in [
            (json!({}), (false, false)),
            (json!({ "sendText": true }), (false, false)),
            (json!({ "answer": true }), (true, false)),
            (json!({ "approve": true }), (true, true)),
        ] {
            f.save(change.clone()).await.unwrap();
            assert_eq!(ready(), wanted, "{change}");
            let deny = json!({ "requestId": id, "decision": "deny", "note": "Synthetic note" });
            for (body, is_open) in [(an_answer(), wanted.0), (allow(), wanted.1), (deny, wanted.1)] {
                let reply = f.post_json(ANSWER, &token, body.clone()).await;
                assert_eq!(reply.status, if is_open { 200 } else { 404 }, "{change} {body}");
                assert_eq!(f.seen().len(), usize::from(is_open));
            }
        }
        assert_eq!((heard.of("answer"), heard.of("approve")), (vec![true], vec![true]));
        assert_eq!(read_json(&f.store.settings)["approve"], json!(true));
        assert_eq!(f.hello(&token).await["approve"], json!(true));
        // The decision shape: exact keys, a note only with deny, 1 to 500 characters, the control rule.
        let note = |decision: &str, note: Value| json!({ "requestId": id, "decision": decision, "note": note });
        for body in [
            json!({ "requestId": id, "decision": "yes" }),
            note("allow", "x".into()),
            note("deny", "".into()),
            note("deny", "n".repeat(501).into()),
            note("deny", "a\u{1b}".into()),
            note("deny", 1.into()),
            json!({ "requestId": id, "decision": "allow", "extra": 1 }),
            json!({ "requestId": id, "decision": "allow", "answers": [] }),
            json!({ "decision": "allow" }),
            json!({ "requestId": "A".repeat(32), "decision": "allow" }),
        ] {
            assert_eq!(f.post_json(ANSWER, &token, body.clone()).await.status, 400, "{body}");
        }
        assert!(f.seen().is_empty());
        let good = note("deny", format!("Tab\tand\nline {}", "é".repeat(480)).into());
        assert_eq!(f.post_json(ANSWER, &token, good).await.status, 200);
        let always = json!({ "requestId": id, "decision": "allow_always" });
        assert_eq!(f.post_json(ANSWER, &token, always).await.status, 200);
        // Turning off answers, or message text, pauses approve_ready without wiping the saved approve switch.
        f.save(json!({ "answer": false })).await.unwrap();
        assert_eq!((ready(), heard.of("approve")), ((false, false), vec![true, false]));
        assert!(f.gateway.status().await.unwrap().approve);
        assert_eq!(read_json(&f.store.settings)["approve"], json!(true));
        assert_eq!(f.post_json(ANSWER, &token, allow()).await.status, 404);
        f.save(json!({ "answer": true, "approve": true })).await.unwrap();
        f.save(json!({ "sendText": false })).await.unwrap();
        assert_eq!((ready(), heard.of("approve")), ((false, false), vec![true, false, true, false]));
        f.save(json!({ "sendText": true, "answer": true, "approve": true })).await.unwrap();
        f.save(json!({ "approve": false })).await.unwrap();
        assert_eq!(read_json(&f.store.settings)["approve"], json!(false));
        assert_eq!(ready(), (true, false));
        assert_eq!((heard.of("approve").last(), heard.of("answer").last()), (Some(&false), Some(&true)));
        f.save(json!({ "approve": true })).await.unwrap();
        f.gateway.stop().await.unwrap();
        assert_eq!(ready(), (false, false));
    });
}

/// `test/phone-approvals.test.mjs`: the half of the gateway. The engine half needs the store of the requests in the server.
#[test]
fn each_switch_combination_gates_the_decision_and_the_answer_bodies_through_the_phone() {
    local(async {
        let (f, _, token) = all_off().await;
        for (change, decision, answers) in [
            (json!({ "sendText": true, "answer": true, "approve": true }), 200, 200),
            (json!({ "sendText": true, "answer": true, "approve": false }), 404, 200),
            (json!({ "sendText": false }), 404, 404),
        ] {
            f.save(change).await.unwrap();
            let body = json!({ "requestId": request_id(), "decision": "allow" });
            assert_eq!(f.post_json(ANSWER, &token, body).await.status, decision);
            assert_eq!(f.post_json(ANSWER, &token, an_answer()).await.status, answers);
        }
    });
}

/// The settings check of 1.19.0 (`git show v1.19.0:src/phone-gateway.mjs`) for a file with phones: an older ASB accepts the `phone.json` that this
/// build writes with the message switch on, so the pairing stays.
fn is_valid_for_1_19(value: &Value) -> bool {
    let mut keys: Vec<&str> = value.as_object().unwrap().keys().map(String::as_str).collect();
    keys.retain(|key| !["sendText", "answer", "approve"].contains(key));
    keys == ["schema", "enabled", "bindAddresses", "port", "devices"]
        && ["sendText", "answer", "approve"].iter().all(|key| value.get(key).is_none_or(Value::is_boolean))
        && value["schema"] == json!(2)
        && value["devices"].as_array().unwrap().iter().all(|device| {
            device.as_object().unwrap().keys().eq(["id", "name", "tokenSha256", "createdAtMs", "lastSeenAtMs"].iter())
        })
}

#[test]
fn the_message_switch_keeps_phone_json_byte_identical_and_its_own_file_and_an_older_asb_still_reads_the_pairing() {
    local(async {
        let (f, heard, token) = all_off().await;
        let file = f.store.next_to_settings("phone-message.json");
        assert_eq!(f.hello(&token).await["message"], json!(false));
        assert!(!f.gateway.status().await.unwrap().message && !f.gateway.message_ready());
        f.save(json!({ "sendText": true })).await.unwrap();
        let before = read(&f.store.settings);
        // On: the own file, 0600 and schema 1; phone.json keeps its exact bytes, so the older ASB reads it as it is.
        assert!(f.save(json!({ "message": true })).await.unwrap().message);
        assert!(f.gateway.message_ready() && f.gateway.files_ready());
        assert_eq!(read(&file), "{\n  \"schema\": 1,\n  \"message\": true\n}\n");
        #[cfg(unix)]
        assert_eq!(mode(&file), 0o600);
        assert_eq!(read(&f.store.settings), before);
        assert!(is_valid_for_1_19(&js::parse(&before).unwrap()));
        assert_eq!(heard.of("message"), [true]);
        let hello = f.get("/phone/v1/hello", &token).await;
        assert_eq!(hello.json()["message"], json!(true));
        // The switch is this PC's own: the file and its path are never sent.
        let status = js::stringify_lossless(&f.gateway.status().await.unwrap().to_json());
        assert!(!hello.text().contains("phone-message") && !status.contains("phone-message"));
        // A save without the field keeps it.
        assert!(f.save(json!({})).await.unwrap().message);
        // Off: writes explicit false so the switch stays off on reload.
        assert!(!f.save(json!({ "message": false })).await.unwrap().message);
        assert_eq!(read(&file), "{\n  \"schema\": 1,\n  \"message\": false\n}\n");
        assert!(!f.gateway.message_ready());
        assert_eq!(heard.of("message"), [true, false]);
        assert_eq!(read(&f.store.settings), before);
        // The message switch does not depend on answer or approve.
        assert_eq!(f.refused(json!({ "message": 1 })).await, (400, "Invalid phone settings.".into()));
        assert!(f.save(json!({ "message": true })).await.unwrap().message);
        // Turning off sendText does not change the message switch or its file.
        let off = f.save(json!({ "sendText": false })).await.unwrap();
        assert!(!off.answer && !off.send_text && off.message && f.gateway.message_ready());
        assert_eq!(read_json(&file), json!({ "schema": 1, "message": true }));
        assert_eq!(heard.of("message"), [true, false, true], "only message changes fire the event");
    });
}

/// `parity/baseline-bugs.md`: when the write of `phone-message.json` fails, `phone.json` has the new port and the listeners stay.
#[test]
fn a_failed_message_file_leaves_the_saved_settings_and_the_old_listeners() {
    local(async {
        let (f, heard, token) = all_off().await;
        std::fs::create_dir(f.store.next_to_settings("phone-message.json.tmp")).unwrap();
        let next = free_port().await;
        assert_eq!(f.refused(json!({ "message": true, "port": next })).await.0, 500);
        assert_eq!(read_json(&f.store.settings)["port"], json!(next));
        assert_eq!(f.hello(&token).await["port"], json!(next));
        assert!(!f.gateway.message_ready() && heard.of("message").is_empty());
    });
}

/// `test/phone-messages.test.mjs` 469 and `test/next-step-answer.test.mjs` 329.
#[test]
fn the_gateway_proxies_messages_without_text_sharing_and_replaces_both_device_headers() {
    local(async {
        let (f, _, _) = all_off().await;
        let local = "claude-desktop-code%3Alocal_11111111";
        let (id, token) = f.pair("Test phone").await;
        f.save(json!({ "sendText": false, "message": true })).await.unwrap();
        let path = format!("/phone/v1/threads/{local}/message");
        // The largest message, with 4 bytes for each character.
        let body = json!({ "messageId": "a".repeat(32), "text": "\u{1fa81}".repeat(32_000) });
        let headers =
            vec![("x-asb-phone-device-id", "ffffffffffff".into()), ("x-asb-phone-device-name", "Fake".into())];
        let ask = |headers| Ask {
            method: Some("POST"),
            token: Some(&token),
            body: body_of(body.clone()),
            headers,
            ..Ask::default()
        };
        assert_eq!(f.ask(&path, ask(headers.clone())).await.status, 200);
        let seen = f.seen().remove(0);
        assert_eq!((&*seen.url, seen.text()), (&*format!("/api/threads/{local}/message"), body.to_string()));
        assert_eq!(seen.header("x-asb-phone-device-id"), Some(&*id));
        assert_eq!(seen.header("x-asb-phone-device-name"), Some("Test%20phone"));
        // A switch change to off gives 404 at the route, before and after the token, and nothing reaches the PC.
        f.save(json!({ "message": false })).await.unwrap();
        assert_eq!(f.ask(&path, ask(Vec::new())).await.both(), no_route());
        let without = Ask { method: Some("POST"), body: body_of(body.clone()), ..Ask::default() };
        assert_eq!(f.ask(&path, without).await.both(), no_route());
        assert_eq!(f.get(&path, &token).await.status, 404);
        // No member route.
        let member = format!("/peer/v1/threads/{local}/message");
        assert_eq!(f.post_json(&member, &token, body.clone()).await.status, 404);
        assert!(f.seen().is_empty());
        // The answer route: the reply of the PC goes on, with the device of the token.
        f.save(json!({ "sendText": true, "answer": true })).await.unwrap();
        let mut ask = ask(headers);
        ask.body = body_of(an_answer());
        assert_eq!(f.ask(&format!("/phone/v1/threads/{local}/answer"), ask).await.status, 200);
        let seen = f.seen().remove(0);
        assert_eq!(seen.header("x-asb-phone-device-id"), Some(&*id));
        assert_eq!(seen.header("x-asb-phone-device-name"), Some("Test%20phone"));
    });
}

/// `test/phone-files.test.mjs` 663, the half of the gateway: the rights of one phone.
#[test]
fn device_rights_govern_phone_actions_and_what_hello_gives() {
    local(async {
        let (f, _, _) = all_off().await;
        f.save(json!({ "sendText": true, "answer": true, "approve": true, "message": true })).await.unwrap();
        let (id, token) = f.pair("Restricted").await;
        let other = f.pair("Unrestricted").await.1;
        let set = async |answer: bool, approve: bool, message: bool| {
            let rights = json!({ "answer": answer, "approve": approve, "message": message });
            f.gateway.update_device_permissions(&id, rights.into()).await.unwrap();
        };
        let hello = async |token: &str| {
            let value = f.hello(token).await;
            ["answer", "approve", "message", "files"].map(|name| value[name].as_bool().unwrap())
        };
        let denied = async |path: &str, body: Value, text: &str| {
            let ask = Ask {
                method: Some("POST"),
                token: Some(&token),
                body: body_of(body),
                headers: vec![("x-asb-file-name", "a.png".into()), ("x-asb-phone-device-id", "ffffffffffff".into())],
                ..Ask::default()
            };
            assert_eq!(f.ask(&format!("/phone/v1/{path}"), ask).await.both(), error(403, text));
        };
        let decision = || json!({ "requestId": request_id(), "decision": "allow" });
        set(false, true, true).await;
        denied("threads/x/answer", an_answer(), "This phone may not answer questions.").await;
        // An approval needs both rights.
        denied("threads/x/answer", decision(), "This phone may not approve requests.").await;
        assert_eq!(hello(&token).await, [false, false, true, true]);
        set(true, false, true).await;
        denied("threads/x/answer", decision(), "This phone may not approve requests.").await;
        assert_eq!(hello(&token).await, [true, false, true, true]);
        set(false, true, false).await;
        denied("threads/x/message", json!({}), "This phone may not send messages.").await;
        denied("files", json!({}), "This phone may not send messages.").await;
        assert_eq!(hello(&token).await, [false; 4]);
        assert_eq!(hello(&other).await, [true; 4]);
        assert!(f.seen().is_empty());
        for (path, body) in [("answer", an_answer()), ("answer", decision()), ("message", json!({}))] {
            assert_eq!(f.post_json(&format!("/phone/v1/threads/x/{path}"), &other, body).await.status, 200);
        }
        f.save(json!({ "sendText": false })).await.unwrap();
        assert_eq!(hello(&other).await, [false, false, true, true]);
        f.save(json!({ "message": false })).await.unwrap();
        assert_eq!(hello(&other).await, [false; 4]);
    });
}
