//! A phone and the boards of one machine with the session of another one (`phone-members.test.mjs` and `phone-approvals.test.mjs`): two whole engines
//! over TLS.

use asb_engine::group::{MemberClient as _, NetworkClient, PeerBody};

use super::*;

const DEVICE: Headers<'_> = &[("x-asb-phone-device-id", "a1b2c3d4e5f6"), ("x-asb-phone-device-name", "Pixel%209")];
const BOARD: Headers<'_> = &[];
const TEXT: &str = "?force=1&text=1";

fn all_on() -> Value {
    json!({ "sendText": true, "answer": true, "message": true, "approve": true })
}

fn closed() -> (u16, Value) {
    (409, json!({ "error": "This question is closed." }))
}

fn answered() -> (u16, Value) {
    (200, json!({ "answered": true }))
}

fn sent() -> (u16, Value) {
    (200, json!({ "sent": true }))
}

/// The home of the phone, and the machine with the session.
struct Pair {
    home: Whole,
    away: Whole,
    /// It sends the requests of the home to the other machine, and keeps them.
    client: Rc<TestClient>,
    /// The row of the session on the home.
    there: String,
}

impl Pair {
    /// Both machines have all switches on, and the phone is paired with the home only.
    async fn new(names: [&'static str; 2], session: Home) -> Self {
        let (client, network) = (Rc::<TestClient>::default(), NetworkClient::default());
        client.answers_later(move |call| network.request(call));
        let home = Whole::new(names[0], Home::new(), |options| use_client(options, &client)).await;
        let home = home.listening(all_on()).await;
        let away = Whole::new(names[1], session, |_| {}).await.listening(all_on()).await;
        home.joined_by(&away).await;
        home.pair_phone().await;
        let there = away.there(LOCAL_ROW);
        Self { home, away, client, there }
    }

    /// The path and the body of each request of the home to this route of the other machine.
    fn requests(&self, route: &str) -> Vec<(String, Value)> {
        let calls = self.client.calls.borrow();
        let calls = calls.iter().filter(|call| call.path.split('?').next() == Some(route));
        calls
            .map(|call| match &call.body {
                Some(PeerBody::Json(body)) => (call.path.clone(), body.to_value()),
                _ => (call.path.clone(), Value::Null),
            })
            .collect()
    }

    /// The row of the session in this list of the home.
    async fn row(&self, query: &str, caller: Headers<'_>) -> Value {
        let list = self.home.client.send("GET", &format!("/api/dashboard{query}"), caller, None).await.json();
        find(list["threads"].as_array().unwrap(), &self.there)
    }

    async fn until_row(&self, what: &str, is_there: impl Fn(&Value) -> bool) {
        polled([&self.home, &self.away], what, async || is_there(&self.row(TEXT, DEVICE).await)).await;
    }

    async fn post(&self, action: &str, caller: Headers<'_>, body: &Value) -> (u16, Value) {
        let answer = self.home.client.send("POST", &route(&self.there, action), caller, Some(&body.to_string())).await;
        (answer.status, answer.json())
    }

    async fn chat(&self, query: &str, caller: Headers<'_>) -> (u16, Value) {
        let path = format!("{}{query}", route(&self.there, "chat"));
        let answer = self.home.client.send("GET", &path, caller, None).await;
        (answer.status, answer.json())
    }

    /// The reply to an agent of the session PC that opens a request.
    async fn open(&self, name: &str, content: Value) -> Value {
        let body = json!({ "provider": "claude", "sessionKey": CLI, name: content });
        let (status, reply) = self.away.post("/api/agent/wait", body).await;
        assert_eq!(status, 200, "{reply}");
        reply
    }

    /// The ID of a request that opens. The home must have told the session PC of its phone.
    async fn opened(&self, name: &str, content: Value) -> String {
        let id = RefCell::new(None);
        polled([&self.home, &self.away], "the open of a request", async || {
            let reply = self.open(name, content.clone()).await;
            id.replace(reply["requestId"].as_str().map(str::to_owned));
            reply["wait"] == true
        })
        .await;
        id.take().unwrap()
    }

    /// What the agent gets for its request.
    async fn wait(&self, id: &str) -> Value {
        self.away.client.send("POST", &format!("/api/agent/wait/{id}"), &[], None).await.json()
    }

    async fn stop(self) {
        self.home.stop().await;
        self.away.stop().await;
    }
}

fn turns(chat: &Value) -> Vec<&str> {
    chat["turns"]
        .as_array()
        .unwrap_or_else(|| panic!("{chat}"))
        .iter()
        .map(|turn| turn["text"].as_str().unwrap())
        .collect()
}

/// The session asks for the next step at its end.
fn with_wrap_up() -> Home {
    let (session, now) = (with_session(), js::now_ms());
    let at = |ago: i64| js::to_iso_string((now - ago) as f64).unwrap();
    let ask = json!({ "recap": "Synthetic recap", "ask": "Synthetic wrap-up ask: go on?", "actions": [{ "label": "Go on" }] });
    let wrap_up = [
        json!({ "type": "assistant", "timestamp": at(8_000), "message": { "role": "assistant", "content": [
            { "type": "tool_use", "id": "wrap-1", "name": "mcp__ccd_turn__wrap_up", "input": ask }] } }),
        json!({ "type": "user", "timestamp": at(6_000), "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "wrap-1", "content": "ok" }] } }),
    ];
    let lines = wrap_up.map(|line| format!("{line}\n")).concat();
    session.append(&format!("<home>/.claude/projects/project-synthetic/{CLI}.jsonl"), &lines, now);
    session
}

/// The answer to it.
fn go_on() -> Value {
    let hash = Sha256::digest(format!("next-step\0{CLI}\0wrap-1"));
    let request: String = hash[..16].iter().map(|byte| format!("{byte:02x}")).collect();
    json!({ "requestId": request, "answers": [{ "selected": ["Go on"] }] })
}

/// `phone-members.test.mjs` 1084
#[test]
fn two_engines_a_member_answer_with_the_device_the_member_chat_one_message_and_the_same_message_id_twice() {
    run(async {
        let pair = Pair::new(["phone-pc", "session-pc"], with_wrap_up()).await;
        let writes = |count: usize| {
            let writes = pair.away.writes();
            assert_eq!((pair.home.writes().len(), writes.len()), (0, count));
            writes
        };
        pair.until_row("the card of the member", |row| row["question"]["live"] == true).await;
        let row = pair.row(TEXT, DEVICE).await;
        let names = ["remote", "canMessage", "chat", "provider", "surface"];
        assert_eq!(
            names.map(|name| row[name].clone()),
            json!([true, true, true, "claude-desktop-code", "app"]).as_array().unwrap()[..]
        );

        assert_eq!(pair.post("answer", DEVICE, &go_on()).await, answered());
        let write = writes(1).remove(0);
        assert_eq!(write["message"]["text"], "Go on");
        let from_device = write["sender"]["sessionId"].clone();

        // The chat with its pages.
        let (status, chat) = pair.chat("", DEVICE).await;
        assert_eq!((status, &chat["api"], &chat["threadId"]), (200, &json!(1), &json!(LOCAL_ROW)));
        assert_eq!(turns(&chat), ["Synthetic task", "Synthetic final reply."]);
        let (_, latest) = pair.chat("?limit=1", DEVICE).await;
        assert_eq!(turns(&latest), ["Synthetic final reply."]);
        let older: String =
            url::form_urlencoded::byte_serialize(latest["older"].as_str().unwrap().as_bytes()).collect();
        let (_, earlier) = pair.chat(&format!("?before={older}"), DEVICE).await;
        assert_eq!((turns(&earlier), earlier.get("older")), (vec!["Synthetic task"], None));

        // The same message again gets the kept reply of the member.
        let message = |id: &str, text: &str| json!({ "messageId": id.repeat(32), "text": text });
        for _ in 0..2 {
            assert_eq!(pair.post("message", DEVICE, &message("a", "Hello from the phone.")).await, sent());
        }
        let write = writes(2).remove(1);
        assert_eq!(
            [&write["message"]["text"], &write["sender"]["sessionId"]],
            [&json!("Hello from the phone."), &from_device]
        );

        // With no phone access on the home, its board still reads and sends, with the same check.
        let off = json!({ "enabled": false, "sendText": false, "message": false });
        pair.home.switch(off.clone()).await;
        assert!(!pair.home.engine.gateway().message_ready() && !pair.home.engine.gateway().send_text_ready());
        assert_eq!(pair.row("?force=1", BOARD).await["canMessage"], true);
        assert_eq!(pair.chat("", BOARD).await.0, 200);
        for _ in 0..2 {
            assert_eq!(pair.post("message", BOARD, &message("b", "Hello from the board.")).await, sent());
        }
        let write = writes(3).remove(2);
        assert_eq!(write["sender"]["name"], "user");
        assert_ne!(write["sender"]["sessionId"], from_device);

        // The same with no phone access on the session PC. Its routes for phones are closed.
        pair.away.switch(off).await;
        pair.away.until_relay(true).await;
        let is_closed = async || {
            pair.away.dashboard().await;
            let pollers = pair.home.engine.group().pollers();
            let state = pollers[0].state();
            state.sessions.as_ref().is_some_and(|sessions| sessions.phone_messages.is_none_or(|flags| !flags.has_chat))
        };
        polled([&pair.home, &pair.away], "the end of the phone flags", is_closed).await;
        assert_eq!(pair.row("?force=1", BOARD).await["canMessage"], true);
        assert_eq!(pair.chat("", BOARD).await.0, 200);
        assert_eq!(pair.post("message", BOARD, &message("b", "Hello from the board.")).await, sent());
        assert_eq!(pair.post("message", BOARD, &message("c", "Board only.")).await, sent());
        assert_eq!(writes(4)[3]["message"]["text"], "Board only.");
        let from_phone = json!({ "threadId": LOCAL_ROW, "messageId": "d".repeat(32), "text": "No.",
            "device": { "id": "a1b2c3d4e5f6", "name": "Pixel 9" } });
        assert_eq!(pair.away.member_get(&pair.home, &format!("/peer/v1/chat?threadId={LOCAL_ROW}")).await.0, 404);
        assert_eq!(pair.away.member_post(&pair.home, "/peer/v1/message", from_phone).await.0, 404);
        let body = Some(Bytes::from(message("d", "No.").to_string()));
        let path = route(LOCAL_ROW, "message").replace("/api/", "/phone/v1/");
        assert_eq!(pair.away.ask(None, "POST", &path, vec![], body).await.0, 404);
        writes(4);
        pair.stop().await;
    });
}

/// `phone-members.test.mjs` 1195, with one member after the other
#[test]
fn two_engines_a_not_live_or_relay_member_row_keeps_its_reason_at_home_and_the_home_refuses_its_send() {
    run(async {
        let session = with_session();
        session.remove("<home>/.claude/sessions/<pid:0>.json");
        let pair = Pair::new(["phone-pc", "session-pc"], session).await;
        for reason in ["not-live", "relay"] {
            if reason == "relay" {
                let live = json!({ "sessionId": CLI, "entrypoint": "claude-desktop", "hostSessionId": LOCAL, "name": "made-up",
                    "peerProtocol": 1, "messagingSocketPath": "/synthetic.sock" });
                pair.away.home.record(0, "<home>/.claude", &live, js::now_ms());
                pair.away.engine.relay().stop().await;
            }
            polled([&pair.home, &pair.away], reason, async || {
                pair.away.dashboard().await;
                pair.row(TEXT, DEVICE).await["messageReason"] == reason
            })
            .await;
            assert_eq!(pair.row(TEXT, DEVICE).await["canMessage"], false);
            // The text is the one of the home: the member has another one for each reason.
            let body = json!({ "messageId": "a".repeat(32), "text": "Hello." });
            let refused = (409, json!({ "error": "This session cannot get messages from the phone." }));
            assert_eq!(pair.post("message", DEVICE, &body).await, refused, "{reason}");
        }
        assert!(pair.away.writes().is_empty());
        pair.stop().await;
    });
}

/// `phone-members.test.mjs` 1228
#[test]
fn two_engines_the_switches_of_the_member_count_for_phones_and_ai_accounts_and_not_for_the_board() {
    run(async {
        let pair = Pair::new(["phone-pc", "session-pc"], with_wrap_up()).await;
        let connector = "g".repeat(43);
        let account =
            PairedPhone { id: "b".repeat(12), name: "Claude connector".into(), token_hash: token_hash(&connector) };
        pair.home.engine.group().phone_paired(account).await;
        pair.until_row("the phones of the group on the member", |row| row["canAttach"] == true).await;
        let has_card = |row: &Value| row["question"]["live"] == true;
        pair.until_row("the card of the member", has_card).await;
        let from = async |token: &str, method: &'static str, path: &str, body: Option<Value>| {
            // A mark of a board does not make a board of it.
            let headers = vec![("authorization", format!("Bearer {token}")), ("x-asb-board", "1".to_owned())];
            pair.home.ask(None, method, path, headers, body.map(|body| Bytes::from(body.to_string()))).await
        };
        let there = |action: &str| route(&pair.there, action).replace("/api/", "/phone/v1/");
        let message = |id: &str| json!({ "messageId": id.repeat(32), "text": "From gateway." });
        for (token, id) in [(PHONE, "0"), (&*connector, "1")] {
            assert_eq!(from(token, "GET", &there("chat?board=1"), None).await.0, 400);
            assert_eq!(from(token, "GET", &there("chat"), None).await.0, 200);
            let mut as_board = message(id);
            as_board["board"] = true.into();
            assert_eq!(from(token, "POST", &there("message"), Some(as_board)).await.0, 400);
            assert_eq!(from(token, "POST", &there("message?board=1"), Some(message(id))).await, sent());
        }
        assert_eq!(pair.away.writes().len(), 2);
        let (chats, messages) = (pair.requests("/peer/v1/chat"), pair.requests("/peer/v1/message"));
        assert_eq!((chats.len(), messages.len()), (2, 2));
        assert!(!chats.iter().any(|(path, _)| path.contains("board=")), "{chats:?}");
        let has_no_mark = |(path, body): &(String, Value)| path == "/peer/v1/message" && body.get("board").is_none();
        assert!(messages.iter().all(has_no_mark), "{messages:?}");

        pair.away.switch(json!({ "sendText": false, "message": false })).await;
        let has_no_messages = |row: &Value| row["canMessage"] == false;
        pair.until_row("the end of the messages", has_no_messages).await;
        let row = pair.row("?force=1", BOARD).await;
        let state =
            |row: &Value| ["canMessage", "messageReason", "chat", "canAttach"].map(|name| row.get(name).cloned());
        assert_eq!(state(&row), [Some(json!(true)), None, Some(json!(true)), None]);
        assert_eq!(pair.chat("", BOARD).await.0, 200);
        let refused = (409, json!({ "error": "This session cannot get messages from the phone." }));
        for token in [PHONE, &connector] {
            let list = from(token, "GET", "/phone/v1/dashboard", None).await.1;
            let row = find(list["threads"].as_array().unwrap(), &pair.there);
            assert_eq!(state(&row), [Some(json!(false)), Some(json!("unsupported")), None, None]);
            let no_chat = (404, json!({ "error": "No chat for this session." }));
            assert_eq!(from(token, "GET", &there("chat"), None).await, no_chat);
            assert_eq!(from(token, "POST", &there("message"), Some(message("d"))).await, refused);
        }
        assert_eq!(pair.post("answer", DEVICE, &go_on()).await, closed());
        assert_eq!(pair.requests("/peer/v1/answer"), []);
        assert_eq!(pair.away.writes().len(), 2);

        pair.away.switch(all_on()).await;
        pair.until_row("the chat and the card again", |row| row["chat"] == true && has_card(row)).await;
        assert_eq!(pair.post("answer", DEVICE, &go_on()).await, answered());
        assert_eq!(pair.requests("/peer/v1/answer").len(), 1);
        assert_eq!(from(&connector, "GET", &there("chat"), None).await.0, 200);
        // The member is gone, and the home did not see it yet: its next list has no chat for an offline member.
        pair.away.engine.gateway().stop().await.unwrap();
        assert_eq!(pair.chat("", BOARD).await, (503, json!({ "error": "Cannot load the chat. Retrying." })));
        let unknown = json!({ "error": "Not confirmed. Try again: the session gets it only once." });
        assert_eq!(pair.post("message", DEVICE, &message("f")).await, (503, unknown));
        pair.stop().await;
    });
}

/// `phone-approvals.test.mjs` 291
#[test]
fn the_phone_answers_questions_and_approvals_on_a_group_member_with_no_local_phone() {
    run(async {
        let pair = Pair::new(["phone-pc", "session-pc"], with_session()).await;
        let questions = json!([{ "question": "Which choice?", "options": [{ "label": "A" }], "multiSelect": false }]);
        let approval = json!({ "kind": "tool", "title": "Allow Bash?",
            "display": [{ "label": "Command", "text": "echo synthetic", "mono": true }], "note": true });
        let asks = || json!({ "questions": questions });
        let choose = |id: &str, label: &str| json!({ "requestId": id, "answers": [{ "selected": [label] }] });
        let is_shown = |name: &'static str, id: Option<&str>| {
            let id = id.map(str::to_owned);
            move |row: &Value| row[name]["requestId"].as_str() == id.as_deref()
        };
        // Hooks always open on the session PC for its local board; its switches decide what exports to the group.
        pair.away.switch(json!({ "sendText": true, "answer": false, "approve": false })).await;
        let _local_only = pair.opened("question", asks()).await;
        pair.until_row("question stays local when answer is off", is_shown("question", None)).await;
        pair.away.requests.close_all(None);
        pair.away.switch(json!({ "sendText": true, "answer": true, "approve": false })).await;
        let asked = pair.opened("question", asks()).await;
        let _local_approval = pair.opened("approval", approval.clone()).await;
        pair.until_row("the question", is_shown("question", Some(&asked))).await;
        assert_eq!(pair.row(TEXT, DEVICE).await.get("approval"), None);
        pair.away.requests.close(&_local_approval);
        assert_eq!(pair.row(TEXT, DEVICE).await["question"], json!({ "requestId": asked, "questions": questions }));
        let plain = pair.row("?force=1", DEVICE).await;
        assert_eq!((plain.get("question"), plain.get("phoneRequest")), (None, None));
        // The answer switch of the home is for its phones, not for its board.
        pair.home.switch(json!({ "sendText": true, "answer": false, "message": true })).await;
        assert_eq!(pair.row(TEXT, DEVICE).await.get("question"), None);
        assert_eq!(pair.row(TEXT, BOARD).await["question"]["requestId"], *asked);
        pair.home.switch(all_on()).await;
        assert_eq!(pair.post("answer", DEVICE, &choose(&asked, "not an option")).await.0, 400);
        assert_eq!(pair.post("answer", DEVICE, &choose(&asked, "A")).await, answered());
        let items = json!([{ "selected": ["A"] }]);
        let chosen = json!({ "state": "answered", "answers": { "Which choice?": "A" }, "answerItems": items });
        assert_eq!(pair.wait(&asked).await, chosen);
        assert_eq!(pair.post("answer", DEVICE, &choose(&asked, "A")).await, closed());
        pair.until_row("the end of the question", is_shown("question", None)).await;

        pair.away.switch(all_on()).await;
        let held = pair.opened("approval", approval.clone()).await;
        pair.until_row("the approval", is_shown("approval", Some(&held))).await;
        let mut shown = approval.clone();
        shown["requestId"] = (*held).into();
        assert_eq!(pair.row(TEXT, DEVICE).await["approval"], shown);
        let deny = json!({ "requestId": held, "decision": "deny", "note": "Synthetic reason" });
        assert_eq!(pair.post("answer", DEVICE, &deny).await, answered());
        assert_eq!(
            pair.wait(&held).await,
            json!({ "state": "answered", "decision": "deny", "note": "Synthetic reason" })
        );

        // A question and an approval of one session, and two answers at the same time.
        let (asked, held) = (pair.opened("question", asks()).await, pair.opened("approval", approval).await);
        let has_both = |row: &Value| is_shown("question", Some(&asked))(row) && is_shown("approval", Some(&held))(row);
        pair.until_row("both cards", has_both).await;
        let (choice, allow) = (choose(&asked, "A"), json!({ "requestId": held, "decision": "allow" }));
        let replies = tokio::join!(pair.post("answer", DEVICE, &choice), pair.post("answer", DEVICE, &allow));
        assert_eq!(replies, (answered(), answered()));
        assert_eq!(pair.wait(&asked).await, chosen);
        assert_eq!(pair.wait(&held).await, json!({ "state": "answered", "decision": "allow" }));

        // The text of the member for a request that a newer one replaced comes through the home.
        let older = pair.opened("question", asks()).await;
        pair.until_row("the older question", is_shown("question", Some(&older))).await;
        let newer = pair.opened("question", asks()).await;
        pair.until_row("the newer question", is_shown("question", Some(&newer))).await;
        let replaced = json!({ "error": asb_core::requests::REPLACED_ERROR });
        assert_eq!(pair.post("answer", DEVICE, &choose(&older, "A")).await, (409, replaced));

        // The end of the switch, and of the phone.
        pair.away.switch(json!({ "sendText": true, "answer": false })).await;
        pair.until_row("no question", is_shown("question", None)).await;
        assert_eq!(pair.wait(&newer).await, json!({ "state": "closed" }));
        pair.away.engine.group().phone_revoked(&"a".repeat(12)).await;
        pair.away.switch(all_on()).await;
        assert_eq!(pair.open("question", asks()).await["wait"], true);
        pair.stop().await;
    });
}
