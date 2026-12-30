//! The group halves of `phone-members`, `phone-approvals`, `next-step-answer`, `activity-messages`, `codex-chat-wiring`, `opencode-chat`,
//! `model-effort`, `opencode-rune`, `asb-sounds`, `board-sync`, `process-ended`, and `usage-sessions` with a made-up gateway and server. The routes of
//! the board for the rows of a member are in the part of the server.

use asb_core::activity::messages::Machine;
use asb_core::agy::screen::AGY_NO_FORM;
use asb_core::machine_group::object;
use asb_core::requests::REPLACED_ERROR;
use asb_core::row::key;
use asb_engine::board::{BuildOptions, RowState, build_switchboard_dashboard};
use asb_engine::gateway::{ChatRequest, TextReply};
use asb_engine::sounds::{Sound, SoundWatcher};

use super::machine_peers::*;
use super::*;
use crate::part_rows::thread;

const CLOSED: &str = "This question is closed.";

fn hex(letter: &str) -> String {
    letter.repeat(32)
}

fn question(label: &str) -> Value {
    json!([{ "question": "Which choice?", "header": "", "options": [{ "label": label, "description": "" }], "multiSelect": false }])
}

fn question_request(letter: &str) -> Value {
    json!({ "kind": "question", "requestId": hex(letter), "questions": question("A") })
}

fn approval_request(letter: &str, extra: Value) -> Value {
    let approval = json!({ "kind": "tool", "title": "Allow Bash?",
        "display": [{ "label": "Command", "text": "echo synthetic", "mono": true }], "note": true });
    json!({ "kind": "approval", "requestId": hex(letter), "approval": with(&approval, extra) })
}

fn card() -> Value {
    let questions = json!([{ "question": "Go on?", "header": "", "options": [{ "label": "Go on", "description": "" }],
        "multiSelect": false, "allowOther": true }]);
    json!({ "kind": "next-step", "requestId": hex("c"), "questions": questions, "live": true, "appActions": ["Commit"] })
}

fn one_row() -> Value {
    exported(&board("b", &[claude(1, json!({}))]))
}

/// The JSON of a request of the first row after the check.
fn requests(value: &Value) -> [Value; 2] {
    let row = good(value).rows.remove(0);
    [row.phone_request, row.phone_question].map(|request| request.map(|request| request.to_value()).unwrap_or_default())
}

#[test]
fn the_flags_of_a_member_have_their_exact_shape_and_are_part_of_the_tag() {
    let value = one_row();
    assert!(value.get("phoneMessages").is_none() && value["rows"][0].get("canMessage").is_none());
    let flags = |has_chat, takes_messages| PhoneMessageFlags { takes_device: true, has_chat, takes_messages };
    let export = || {
        let own = asb_core::machine_group::Own { machine_id: id("b"), name: "engine-b".into() };
        LocalExport::of(&board("b", &[claude(1, json!({}))]), own, NOW as f64)
    };
    let tag = |flags: Option<PhoneMessageFlags>| {
        let flags = object(flags.map(|flags| ("phoneMessages", flags.to_json())));
        export().body(&flags, |_| String::new()).etag
    };
    assert_ne!(tag(Some(flags(true, false))), tag(Some(flags(false, false))));
    assert_ne!(tag(Some(flags(true, true))), tag(Some(flags(true, false))));
    assert_eq!(tag(Some(flags(true, false))), tag(Some(flags(true, false))));
    assert_ne!(tag(None), tag(Some(flags(false, false))));
    // Another shape drops only the flag, never a row or the export.
    let sent = json!({ "api": 1, "device": true, "chat": true, "message": true });
    let read =
        |messages: Value, tools: Value| good(&with(&value, json!({ "phoneMessages": messages, "phoneTools": tools })));
    let got = read(sent.clone(), json!(true));
    assert_eq!((got.phone_messages, got.phone_tools), (Some(flags(true, true)), true));
    assert_eq!(flags(true, true).to_json().to_value(), sent);
    for bad in [
        json!({ "api": 2, "device": true, "chat": true, "message": true }),
        json!({ "api": 1, "device": true, "chat": true }),
        json!({ "api": 1, "device": true, "chat": true, "message": "yes" }),
        json!({ "api": 1, "device": true, "chat": 1, "message": true }),
        with(&sent, json!({ "extra": 1 })),
        Value::Null,
        json!("x"),
        json!([]),
    ] {
        let got = read(bad.clone(), json!(true));
        assert_eq!((got.phone_messages, got.rows.len()), (None, 1), "{bad}");
    }
    for bad in [json!(false), json!(1), json!("true"), Value::Null, json!({})] {
        let got = read(sent.clone(), bad.clone());
        assert_eq!((got.phone_tools, got.phone_messages, got.rows.len()), (false, Some(flags(true, true)), 1), "{bad}");
    }
}

#[test]
fn a_bad_message_field_of_a_member_row_drops_only_that_field() {
    let value = one_row();
    let read = |extra: Value| {
        let row = good(&with_row(&value, 0, extra)).rows.remove(0);
        (row.can_message, row.message_reason)
    };
    for reason in ["unsupported", "not-live", "relay"] {
        let got = read(json!({ "canMessage": false, "messageReason": reason }));
        assert_eq!(got, (Some(false), Some(reason.to_owned())));
    }
    for bad in [json!("other"), json!(""), json!("Not-live"), json!(7), Value::Null, json!({ "x": 1 })] {
        assert_eq!(read(json!({ "canMessage": false, "messageReason": bad })), (Some(false), None), "{bad}");
    }
    assert_eq!(read(json!({ "canMessage": "yes", "messageReason": 7 })), (None, None));
}

#[test]
fn a_member_row_keeps_its_requests_a_question_only_beside_an_approval_and_a_bad_card_drops_only_the_card() {
    let value = one_row();
    let sent = |extra: Value| requests(&with_row(&value, 0, extra));
    let (approval, question) = (approval_request("a", json!({})), question_request("c"));
    let both = json!({ "phoneRequest": approval, "phoneQuestion": question });
    assert_eq!(sent(both), [approval, question.clone()]);
    assert_eq!(sent(json!({ "phoneRequest": question, "phoneQuestion": question })), [question, Value::Null]);
    let labeled = approval_request("a", json!({ "allowLabel": "Always allow matching actions", "note": false }));
    assert_eq!(sent(json!({ "phoneRequest": labeled })), [labeled, Value::Null]);
    assert_eq!(sent(json!({ "phoneRequest": card() })), [card(), Value::Null]);
    for bad in [
        json!({ "live": "yes" }),
        json!({ "questions": [{ "question": "Go on?", "options": [] }] }),
        json!({ "appActions": ["x".repeat(201)] }),
    ] {
        assert_eq!(sent(json!({ "phoneRequest": with(&card(), bad.clone()) })), [Value::Null, Value::Null], "{bad}");
    }
}

#[test]
fn a_member_row_exports_its_model_and_effort_and_a_bad_value_drops_only_the_field() {
    let of = |model: &str, effort: &str| {
        exported(&board("b", &[claude(1, json!({ "model": model, "reasoningEffort": effort }))]))
    };
    let value = of("claude-opus-5-5", "max");
    let read = |extra: Value| {
        let row = good(&with_row(&value, 0, extra)).rows.remove(0);
        json!([field(&row, "id"), field(&row, "model"), field(&row, "effort")])
    };
    let row_id = row_id(1);
    assert_eq!(read(json!({})), json!([row_id, "claude-opus-5-5", "max"]));
    for model in [json!(""), json!("a".repeat(65)), json!(5)] {
        assert_eq!(read(json!({ "model": model })), json!([row_id, null, "max"]));
    }
    for effort in [json!("MAX"), json!("a".repeat(17))] {
        assert_eq!(read(json!({ "effort": effort })), json!([row_id, "claude-opus-5-5", null]));
    }
    // A bad value in the local list does not go out.
    let bad = &of("", "MAX")["rows"][0];
    assert_eq!((bad.get("model"), bad.get("effort")), (None, None));
}

#[test]
fn the_session_list_for_a_member_has_no_mark_of_this_machine_and_no_message_text() {
    const SECRET: &str = "Secret fixture text.";
    let mut own = board("b", &[claude(1, json!({ "lifecycleRunning": true, "agentActivityAtMs": NOW }))]);
    let hidden = [
        "pinned",
        "pinIndex",
        "manualUnread",
        "unread",
        "drawer",
        "drawerUntilMs",
        "muted",
        "mutedUntilMs",
        "mutedAtMs",
        "pending",
        "text",
        "lastMessage",
        "preview",
        "questionText",
        "messages",
    ];
    for name in hidden {
        own.threads[0].set(name, SECRET);
    }
    let value = exported(&own);
    assert_eq!(value["rows"].as_array().unwrap().len(), 1);
    assert_eq!(without(&value["rows"][0], &hidden), value["rows"][0]);
    assert!(!js::stringify(&value).contains(SECRET));
}

#[test]
fn a_member_opencode_row_never_gets_can_open_or_the_rune_flag() {
    let session = |id: &str, extra: Value| {
        let base = json!({ "id": id, "externalId": id, "provider": "opencode", "source": "opencode-db", "title": "Made-up", "cwd": "/work/x",
            "updatedAtMs": NOW });
        Arc::new(thread(&with(&base, extra)))
    };
    let machine = Machine { machine_id: id("b"), name: "engine-b".into() };
    let options = BuildOptions {
        now_ms: NOW as f64,
        machine: &machine,
        has_open_code_programs: true,
        rune_scheme: Some("opencode-rune"),
        next_step: &|_| None,
    };
    let threads = vec![session("ses_one", json!({})), session("ses_two", json!({ "inRune": true }))];
    let own = build_switchboard_dashboard(&threads.into_iter().collect(), vec![], &options, &mut RowState::default());
    assert!(own.threads.iter().any(|row| row.flag("opensInRune")), "{}", own.to_json());
    let value = exported(&own);
    for sent in value["rows"].as_array().unwrap() {
        assert_eq!(without(sent, &["canOpen", "appDeepLink", "opensInRune", "inRune", "openChoice"]), *sent);
    }
    for row in &merged(board("a", &[]), &value).threads {
        let names = ["remote", "canOpen", "opensInRune", "appDeepLink"];
        assert_eq!(fields(row, &names), json!([true, false, null, ""]));
    }
}

/// The member path of a chat row of `codex-chat-wiring` and `opencode-chat`.
#[test]
fn the_merge_carries_a_chat_row_of_codex_and_opencode_with_the_rights_of_its_member() {
    let flags = json!({ "api": 1, "device": true, "chat": true, "message": true });
    for provider in ["codex", "opencode"] {
        let session = json!({ "id": format!("{provider}:x"), "externalId": "x", "provider": provider, "title": "Peer task", "updatedAtMs": NOW });
        let value = exported(&board("b", &[session]));
        let shown = |rights: Value, flags: &Value| {
            let value = with(&with_row(&value, 0, rights), json!({ "phoneMessages": flags }));
            let board = merged(board("a", &[]), &value);
            fields(&board.threads[0], &["chat", "canMessage", "messageReason"])
        };
        let good = json!({ "chat": true, "canMessage": true });
        assert_eq!(shown(good.clone(), &flags), json!([true, true, null]), "{provider}");
        // An older member has no flag.
        assert_eq!(shown(good, &Value::Null), json!([null, null, null]), "{provider}");
        // No reader on the member.
        let bad = json!({ "canMessage": false, "messageReason": "not-live" });
        assert_eq!(shown(bad, &flags), json!([null, false, "not-live"]), "{provider}");
    }
}

#[test]
fn the_member_export_carries_process_ended_and_the_member_row_gets_the_same_attention() {
    let session = |is_ended: bool| {
        claude(
            1,
            json!({ "lifecycleRunning": true, "agentStartedAtMs": NOW - 5000, "agentActivityAtMs": NOW - 1000,
                "transcriptActivityAtMs": NOW - 1000, "cliProcessEnded": is_ended }),
        )
    };
    let value = |is_ended| exported(&board("b", &[session(is_ended)]));
    assert_eq!(value(true)["rows"][0]["processEnded"], true);
    assert_eq!(value(false)["rows"][0].get("processEnded"), None);
    assert_eq!(good(&with_row(&value(true), 0, json!({ "processEnded": "yes" }))).rows, []);
    run(async {
        // An older member sends no such field.
        for is_old in [false, true] {
            let tracker = tracker();
            let mut last = Row::default();
            for is_ended in [false, true] {
                let mut value = value(is_ended);
                if is_old {
                    value["rows"][0] = without(&value["rows"][0], &["processEnded"]);
                }
                let mut board = merged(board("a", &[]), &value);
                tracker.observe(&mut board, None).await;
                last = board.threads.remove(0);
            }
            assert_eq!(fields(&last, &["remote", "state"]), json!([true, "unknown"]));
            assert_eq!(last.flag(key::PROCESS_ENDED), !is_old);
            let names = ["failedAttention", "completionAttention", "unread", "pending", "pendingSource", "alert"];
            let source = if is_old { "" } else { "observed-failure" };
            assert_eq!(fields(&last, &names), json!([!is_old, false, !is_old, !is_old, source, !is_old]));
        }
    });
}

/// `asb-sounds.test.mjs`: one member row through the merge, the marks, and the sounds.
#[test]
fn a_task_of_a_member_that_ends_gets_its_mark_and_one_done_sound_also_around_a_short_outage() {
    run(async {
        for ends_before in [false, true] {
            let clock = Rc::new(Cell::new(NOW));
            let played: Rc<RefCell<Vec<Sound>>> = Rc::default();
            let play = played.clone();
            let mut watcher = SoundWatcher::new(move |sound| play.borrow_mut().push(sound), || true);
            let tracker = tracker();
            let mut last_ok_at_ms = 0;
            let mut scan = async |state: &str, completion_at_ms: i64, is_online: bool| {
                clock.set(clock.get() + 10_000);
                if is_online {
                    last_ok_at_ms = clock.get();
                }
                let task = json!({ "id": "task", "externalId": "task", "provider": "codex", "providerLabel": "Codex", "title": "Task",
                    "state": state, "nativeUnread": null, "completionAtMs": completion_at_ms, "updatedAtMs": clock.get() });
                let value = with(&empty(), json!({ "rows": [task] }));
                let empty = Board { generated_at_ms: clock.get() as f64, ..Board::default() };
                let mut board = merged_with(empty, &value, is_online, last_ok_at_ms);
                tracker.observe(&mut board, None).await;
                // The server leaves the rows of an offline member out.
                watcher.update(board.threads.iter().filter(|row| !row.hidden.offline_member), false);
                board.threads.remove(0)
            };
            assert_eq!(scan("working", 0, true).await.text(key::STATE), "working");
            let state = if ends_before { "idle" } else { "working" };
            let done_at_ms = if ends_before { NOW + 5_000 } else { NOW + 35_000 };
            if ends_before {
                assert!(scan(state, done_at_ms, true).await.flag("completionAttention"));
            }
            let before = if ends_before { vec![Sound::Done] } else { vec![] };
            for _ in 0..3 {
                assert_eq!(
                    scan(state, if ends_before { done_at_ms } else { 0 }, false).await.text(key::STATE),
                    "unknown"
                );
                assert_eq!(*played.borrow(), before);
            }
            for _ in 0..2 {
                let back = scan("idle", done_at_ms, true).await;
                assert_eq!(fields(&back, &["state", "completionAttention"]), json!(["idle", true]));
                assert_eq!(*played.borrow(), [Sound::Done], "{ends_before}");
            }
        }
    });
}

fn empty() -> Value {
    super::machine_group::empty_export("b")
}

fn phone(added_by: &str) -> Value {
    json!({ "deviceId": "a".repeat(12), "name": "Phone", "tokenHash": pin("f"), "addedBy": id(added_by), "addedAtMs": 1 })
}

fn device() -> PeerDevice {
    PeerDevice { id: "phone-1".into(), name: "Pixel 9".into() }
}

async fn sessions(group: &MachineGroup, etag: &str) -> TextReply {
    group.sessions(Some(etag.to_owned())).await.unwrap()
}

async fn sessions_json(group: &MachineGroup) -> Value {
    js::parse(&sessions(group, "").await.body).unwrap()
}

#[test]
fn the_group_sessions_reply_carries_the_flags_of_the_own_switches_with_a_phone_in_the_group_only() {
    run(async {
        let alone = |phones: Value| group(json!([member("a", "apc")]), json!({ "phones": phones }));
        let world = World::with_group(&alone(json!([phone("a")])));
        world.gateway.can_send_text.set(true);
        let machine = world.started().await;
        TestServer::of(&machine, Board::default);
        let flags = |chat: bool, message: bool| json!({ "api": 1, "device": true, "chat": chat, "message": message });
        assert_eq!(sessions_json(&machine).await["phoneMessages"], flags(true, false));
        // A switch change gives a new tag.
        let etag = sessions(&machine, "").await.etag;
        assert_eq!(sessions(&machine, &etag).await.status, 304);
        world.gateway.can_message.set(true);
        let next = sessions(&machine, &etag).await;
        assert_eq!((next.status, &js::parse(&next.body).unwrap()["phoneMessages"]), (200, &flags(true, true)));
        assert_ne!(next.etag, etag);
        let same = sessions(&machine, &next.etag).await;
        assert_eq!((same.status, &*same.body), (304, ""));
        world.gateway.can_send_text.set(false);
        assert_eq!(sessions_json(&machine).await["phoneMessages"], flags(false, true));
        machine.stop().await;
        world.save(&alone(json!([])));
        let machine = world.started().await;
        TestServer::of(&machine, Board::default);
        assert_eq!(sessions_json(&machine).await.get("phoneMessages"), None);
        machine.stop().await;
    });
}

#[test]
fn an_answer_goes_with_its_device_only_to_a_member_with_the_flag_and_only_known_texts_come_back() {
    run(async {
        let world = World::with_group(&group(
            json!([member("a", "apc"), member("b", "member")]),
            json!({ "phones": [phone("a")] }),
        ));
        let has_flag = Rc::new(Cell::new(true));
        let answer = Rc::new(RefCell::new((200, json!({ "answered": true }))));
        let (flag, next) = (has_flag.clone(), answer.clone());
        world.client.answers(move |call| {
            let flags = json!({ "phoneMessages": { "api": 1, "device": true, "chat": true, "message": true } });
            Some(match &*call.path {
                "/peer/v1/sessions" => reply(200, if flag.get() { with(&empty(), flags) } else { empty() }),
                "/peer/v1/answer" => reply(next.borrow().0, next.borrow().1.clone()),
                _ => reply(503, Value::Null),
            })
        });
        let machine = world.started().await;
        let mut row = Row::default();
        row.set(key::ID, member_row_id(1));
        row.set(key::MACHINE_ID, id("b"));
        let send = async || {
            let reply = machine
                .answer_member(&row, json!({ "requestId": hex("a"), "answers": [] }).into(), Some(device()))
                .await;
            json!([reply.status, reply.body.to_value()])
        };
        let sent = || match world.client.take("/peer/v1/answer").pop().map(|call| (call.method, call.body)) {
            Some(("POST", Some(PeerBody::Json(body)))) => body.to_value(),
            other => panic!("{other:?}"),
        };
        let body = json!({ "threadId": row_id(1), "answer": { "requestId": hex("a"), "answers": [] } });
        assert_eq!(send().await, json!([200, { "answered": true }]));
        assert_eq!(sent(), with(&body, json!({ "device": { "id": "phone-1", "name": "Pixel 9" } })));
        has_flag.set(false);
        world.timers.fire(5000).await;
        assert_eq!(send().await, json!([200, { "answered": true }]));
        assert_eq!(sent(), body);
        for error in [asb_engine::targets::NATIVE_UNAVAILABLE_LINUX, AGY_NO_FORM, REPLACED_ERROR] {
            answer.replace((409, json!({ "error": error })));
            assert_eq!(send().await, failure(409, error));
        }
        for (status, body, wanted) in [
            (409, json!({ "error": "Another text" }), failure(409, CLOSED)),
            (404, json!({ "error": "Route is not available." }), failure(409, CLOSED)),
            (400, json!({ "error": "x" }), failure(400, "Invalid answer.")),
            (500, Value::Null, failure(503, "Cannot save the answer on the session machine.")),
        ] {
            answer.replace((status, body));
            assert_eq!(send().await, wanted);
        }
        machine.stop().await;
    });
}

#[test]
fn a_member_answer_and_a_member_message_take_a_device_only_with_a_good_id_and_name() {
    run(async {
        let world = World::with_group(&group(json!([member("a", "apc")]), json!({})));
        world.gateway.can_message.set(true);
        let machine = world.started().await;
        let server = TestServer::of(&machine, Board::default);
        let answer = async |extra: Value| {
            both(machine.answer(with(&json!({ "threadId": row_id(1), "answer": {} }), extra).into()).await)
        };
        let base = json!({ "threadId": row_id(1), "messageId": hex("a"), "text": "Hello." });
        let message = async |extra: Value| both(machine.message(Some(with(&base, extra).into()), pin("b")).await);
        assert_eq!(answer(json!({})).await, json!([200, { "answered": true }]));
        assert_eq!(server.last_call(), json!([row_id(1), {}, null]));
        for name in ["Pixel 9".to_owned(), "x".repeat(256), "🪁".repeat(256)] {
            let device = json!({ "id": "a", "name": name });
            assert_eq!(answer(json!({ "device": device })).await, json!([200, { "answered": true }]));
            assert_eq!(server.last_call(), json!([row_id(1), {}, device]));
            assert_eq!(message(json!({ "device": device })).await, json!([200, { "sent": true }]));
            assert_eq!(server.last_call(), json!([row_id(1), hex("a"), "Hello.", null, device, null, false]));
        }
        let count = server.calls.borrow().len();
        let bad_names = [Value::Null, json!(5), json!({}), json!(["a"]), json!("bell\u{7}"), json!("x".repeat(257))];
        let bad = bad_names.into_iter().map(|name| json!({ "id": "a", "name": name })).chain([
            json!({ "id": "bad id!", "name": "x" }),
            json!({ "id": "a" }),
            json!({ "id": "a", "name": "x", "extra": 1 }),
            Value::Null,
            json!("x"),
        ]);
        for device in bad {
            assert_eq!(answer(json!({ "device": device })).await, failure(400, "Invalid answer."), "{device}");
            assert_eq!(message(json!({ "device": device })).await, failure(400, "Invalid message."), "{device}");
        }
        assert_eq!(answer(json!({ "extraneous": 1 })).await, failure(400, "Invalid answer."));
        assert_eq!(server.calls.borrow().len(), count);
        // The switch counts for a phone only; a board message may carry files too.
        world.gateway.can_message.set(false);
        let device = json!({ "id": "a", "name": "x" });
        assert_eq!(message(json!({ "device": device })).await, failure(404, "Route is not available."));
        assert_eq!(message(json!({ "device": device, "board": true })).await, json!([200, { "sent": true }]));
        assert_eq!(server.last_call()[6], true);
        let with_files = json!({ "device": device, "board": true, "files": [hex("b")] });
        assert_eq!(message(with_files).await, json!([200, { "sent": true }]));
        assert_eq!(server.last_call()[5], format!("{}:a", pin("b")));
        assert_eq!(server.last_call()[6], true);
        world.gateway.can_message.set(true);
        assert_eq!(message(json!({ "device": device, "files": [hex("b")] })).await, json!([200, { "sent": true }]));
        assert_eq!(server.last_call()[5], format!("{}:a", pin("b")));
        machine.stop().await;
    });
}

#[test]
fn the_member_chat_needs_the_switch_for_a_phone_only_and_gives_the_cursor_only_to_a_machine_that_knows_it() {
    run(async {
        let world = World::with_group(&group(json!([member("a", "apc")]), json!({})));
        let machine = world.started().await;
        TestServer::of(&machine, Board::default);
        let chat = async |board: bool, limit: Option<u32>| {
            let request = ChatRequest { thread_id: row_id(1), tools: false, before: None, limit, board };
            both(machine.chat(request).await)
        };
        assert_eq!(chat(false, None).await, failure(404, "Route is not available."));
        let body = json!({ "api": 1, "threadId": row_id(1), "more": true, "turns": [] });
        assert_eq!(chat(true, None).await, json!([200, body]));
        world.gateway.can_send_text.set(true);
        assert_eq!(chat(false, None).await, json!([200, body]));
        assert_eq!(chat(false, Some(5)).await, json!([200, with(&body, json!({ "older": "cursor" }))]));
        machine.stop().await;
    });
}

/// `phone-approvals.test.mjs` 291 and `next-step-answer.test.mjs` 491: the phone PC `a`, the session PC `b`, and an old member `c`.
#[test]
fn a_phone_pc_gets_the_open_requests_and_the_card_of_a_member_under_the_switches_of_that_member() {
    run(async {
        let members = json!([member("a", "phone-pc"), member("b", "session-pc"), member("c", "old-pc")]);
        let saved = |letter: &str| {
            with(
                &group(members.clone(), json!({ "phones": [phone("a")] })),
                json!({ "self": { "machineId": id(letter), "name": if letter == "a" { "phone-pc" } else { "session-pc" } } }),
            )
        };
        let (home, away) = (World::with_group(&saved("a")), World::of("b", "192.168.1.11"));
        away.save(&saved("b"));
        let host = away.started().await;
        let has_card = Rc::new(Cell::new(false));
        let shows_card = has_card.clone();
        let host_server = TestServer::of(&host, move || {
            let mut own = board("b", &[claude(1, json!({})), claude(2, json!({}))]);
            if shows_card.get() {
                for row in &mut own.threads {
                    row.hidden.next_step = Some(card().into());
                }
                // This session asks a real question.
                own.threads[1].hidden.real_question = true;
            }
            own
        });
        let remote = host.clone();
        home.client.answers_later(move |call| {
            let remote = remote.clone();
            Box::pin(async move {
                let is_old = call.fingerprint == pin("c");
                Ok(match &*call.path {
                    "/peer/v1/sessions" if is_old => {
                        let bad = json!({ "kind": "question", "requestId": hex("d"), "questions": [] });
                        let rows = json!([{ "id": "old-row", "state": "waiting", "questionPending": true },
                            { "id": "bad-record", "state": "waiting", "phoneRequest": bad }]);
                        reply(200, json!({ "api": 1, "machineId": id("c"), "keys": {}, "incoming": [], "rows": rows }))
                    }
                    "/peer/v1/sessions" => {
                        let got = remote.sessions(Some(call.etag)).await.unwrap();
                        let body = js::parse_lossless(&got.body).unwrap_or(Lossless::Null);
                        ClientReply { etag: got.etag, ..reply(got.status, body) }
                    }
                    "/peer/v1/answer" => {
                        let Some(PeerBody::Json(body)) = call.body else { panic!("no body") };
                        let got = remote.answer(body).await.unwrap();
                        reply(got.status, got.body)
                    }
                    _ => reply(503, Value::Null),
                })
            })
        });
        let viewer = home.started().await;
        let server = TestServer::of(&viewer, Board::default);
        let poll = async || home.timers.fire_all(&[2000, 5000]).await;
        let shown = |row_id: &str| -> Value {
            let board = server.scan();
            let requests = &row(&board, row_id).hidden.member_requests;
            requests.iter().map(|request| request.to_value()).collect()
        };
        let remote_id = member_row_id(1);
        for name in ["old-row", "bad-record"] {
            assert_eq!(shown(&format!("m:{}:{name}", id("c"))), json!([]));
        }
        // The answer switch of the member is off.
        let request = question_request("1");
        host_server.opens(&row_id(1), request.clone());
        poll().await;
        assert_eq!(shown(&remote_id), json!([]));
        away.gateway.can_answer.set(true);
        poll().await;
        assert_eq!(shown(&remote_id), json!([request]));
        assert_eq!(shown(&member_row_id(2)), json!([]));
        // The approval switch is another one; the approval comes first.
        let approval = approval_request("2", json!({}));
        host_server.requests.borrow_mut().insert(0, (row_id(1), approval.clone().into()));
        poll().await;
        assert_eq!(shown(&remote_id), json!([request]));
        away.gateway.can_approve.set(true);
        poll().await;
        assert_eq!(shown(&remote_id), json!([approval, request]));
        // The answer goes to the member, and its refusal comes back.
        let answer = json!({ "requestId": hex("1"), "answers": [{ "selected": ["A"] }] });
        let board = server.scan();
        let send = async || {
            let reply = viewer.answer_member(row(&board, &remote_id), answer.clone().into(), None).await;
            json!([reply.status, reply.body.to_value()])
        };
        assert_eq!(send().await, json!([200, { "answered": true }]));
        assert_eq!(host_server.last_call(), json!([row_id(1), answer, null]));
        host_server.refusal.replace(Some(REPLACED_ERROR));
        assert_eq!(send().await, failure(409, REPLACED_ERROR));
        // The next-step card, only with no open request and no real question.
        has_card.set(true);
        poll().await;
        assert_eq!(shown(&remote_id), json!([approval, request]));
        assert_eq!(shown(&member_row_id(2)), json!([]));
        host_server.requests.take();
        poll().await;
        assert_eq!(shown(&remote_id), json!([card()]));
        away.gateway.can_answer.set(false);
        poll().await;
        assert_eq!(shown(&remote_id), json!([]));
        // With no phone in the group there is no card.
        away.gateway.can_answer.set(true);
        host.phone_revoked(&"a".repeat(12)).await;
        assert_eq!(good(&sessions_json(&host).await).rows[0].phone_request, None);
        viewer.stop().await;
        host.stop().await;
    });
}

#[test]
fn a_phone_that_is_paired_with_another_member_can_take_a_request_while_that_member_answers_its_polls() {
    run(async {
        let world = World::with_group(&group(
            json!([member("a", "apc"), member("b", "phone-pc")]),
            json!({ "phones": [phone("b")] }),
        ));
        let answers = Rc::new(RefCell::new(json!({ "approve": false, "recent": false })));
        let next = answers.clone();
        world.client.answers(move |call| {
            Some(if call.path == "/peer/v1/sessions" {
                reply(200, with(&empty(), json!({ "phoneAnswers": *next.borrow() })))
            } else {
                reply(503, Value::Null)
            })
        });
        let machine = world.started().await;
        // A question, an approval, and an approval that needs a phone that was here in the last minute.
        let ready = || {
            [(true, false), (false, false), (false, true)]
                .map(|(is_question, seen)| machine.member_phone_ready(is_question, seen))
        };
        assert_eq!(ready(), [true, false, false]);
        for (value, wanted) in [
            (json!({ "approve": true, "recent": false }), [true, true, false]),
            (json!({ "approve": true, "recent": true }), [true, true, true]),
            (json!({ "approve": 1, "recent": true }), [false; 3]),
        ] {
            answers.replace(value.clone());
            world.timers.fire(5000).await;
            assert_eq!(ready(), wanted, "{value}");
        }
        answers.replace(json!({ "approve": true, "recent": true }));
        world.timers.fire(5000).await;
        world.advance(9_999);
        assert_eq!(ready(), [true; 3]);
        world.advance(1);
        assert_eq!(ready(), [false; 3]);
        machine.stop().await;
    });
}

#[test]
fn the_activity_of_a_member_has_only_valid_fields_and_an_offline_member_keeps_its_last_records() {
    run(async {
        let world = World::with_group(&group(json!([member("a", "engine-a"), member("b", "engine-b")]), json!({})));
        let message = |id: &str, status: &str| json!({ "id": id, "from": "x", "to": "y", "atMs": NOW - 1000, "status": status, "reason": "", "direction": "in" });
        let tokens = json!({ "uncached": 1, "cacheRead": 2, "cacheWrite": 3, "output": 4 });
        let session = json!({ "id": "s-1", "app": "codex", "title": "Remote task", "models": [{ "model": "gpt-5", "tokens": tokens }] });
        let bad_tokens =
            json!({ "models": [{ "model": "gpt-5", "tokens": with(&tokens, json!({ "uncached": -1 })) }] });
        let sent = json!({ "messages": [message("m-1", "accepted"), message("m-2", "held"), message("m-3", "bogus")], "usage": [],
            "scan": { "complete": true, "files": 0, "scannedFiles": 0 },
            "sessions": [with(&session, json!({ "cost": 0.25, "text": "Leak" })), with(&session, bad_tokens)] });
        let is_up = Rc::new(Cell::new(true));
        let up = is_up.clone();
        world.client.answers(move |call| match &*call.path {
            "/peer/v1/sessions" => Some(reply(200, empty())),
            path if path.starts_with("/peer/v1/activity") => up.get().then(|| reply(200, sent.clone())),
            _ => Some(reply(503, Value::Null)),
        });
        let machine = world.started().await;
        let member = async || machine.activity(Period::Days7).await.remove(0);
        let asked = || {
            let calls = world.client.take("/peer/v1/activity");
            calls.into_iter().map(|call| (call.path, call.timeout.as_millis(), call.max_bytes)).collect::<Vec<_>>()
        };
        let first = member().await;
        assert_eq!((first.is_online, first.last_report_at_ms), (true, NOW));
        let ids = |member: &MemberReport| -> Vec<String> {
            member.messages().messages.iter().map(|record| record.id.clone()).collect()
        };
        assert_eq!(ids(&first), ["m-1", "m-2"]);
        let kept = first.usage().sessions;
        assert_eq!((kept.len(), &*kept[0].id, &*kept[0].title), (1, "s-1", "Remote task"));
        let request = ("/peer/v1/activity?period=7d".to_owned(), 5000, 16 * 1024 * 1024);
        assert_eq!(asked(), std::slice::from_ref(&request));
        // 30 s with no second request.
        world.advance(10_000);
        member().await;
        assert_eq!(asked(), []);
        is_up.set(false);
        world.advance(30_000);
        let offline = member().await;
        assert_eq!(asked(), [request]);
        assert_eq!((offline.is_online, offline.last_report_at_ms, ids(&offline)), (false, NOW, ids(&first)));
        machine.activity(Period::All).await;
        assert_eq!(asked()[0].0, "/peer/v1/activity?period=all");
        machine.stop().await;
    });
}

#[test]
fn a_message_record_of_a_member_keeps_only_a_valid_hash_label_and_text() {
    let base = json!({ "id": "claude:synthetic", "from": "alpha-main", "to": "beta-helper", "atMs": NOW, "direction": "out",
        "status": "accepted", "reason": "" });
    let read = |extra: Value| {
        let value = json!({ "messages": [with(&base, extra)], "usage": [] });
        let record = ActivityReply::read(&value.into()).unwrap().messages[0].clone();
        json!([record.body.hash, record.label, record.body.text])
    };
    let text = "😀".repeat(2001);
    let good = json!({ "hash": "abcdef0123456789", "label": "beta-helper", "text": text, "privateField": "discard" });
    assert_eq!(read(good), json!(["abcdef0123456789", "beta-helper", text]));
    for hash in
        [json!(""), json!("ABCDEF0123456789"), json!("z".repeat(16)), json!("a".repeat(17)), Value::Null, json!(7)]
    {
        assert_eq!(read(json!({ "hash": hash })), json!([null, "", null]), "{hash}");
    }
    for label in [json!("x".repeat(121)), Value::Null, json!(7)] {
        assert_eq!(read(json!({ "label": label }))[1], "");
    }
    for text in [json!("😀".repeat(2002)), Value::Null, json!(7)] {
        assert_eq!(read(json!({ "text": text }))[2], Value::Null);
    }
    assert_eq!(ActivityReply::read(&json!({ "messages": {} }).into()), None);
    // Each app name shows; a long one or no text is dropped.
    let usage = |app: Value| json!({ "app": app, "model": "m", "hourMs": 3_600_000, "tokens": { "uncached": 1, "cacheRead": 0, "cacheWrite": 0, "output": 1 } });
    let apps = ["codex", "claude", "opencode", "antigravity", "grok", "pi", "cursor"].map(Value::from);
    let all = apps.iter().cloned().chain([json!("x".repeat(201)), json!(7)]).map(usage).collect::<Value>();
    let reply = ActivityReply::read(&json!({ "messages": [], "usage": all }).into()).unwrap();
    assert_eq!(reply.usage.iter().map(|record| json!(&*record.app)).collect::<Vec<_>>(), apps);
    // An older member sends no sessions.
    assert_eq!(reply.sessions, None);
}
