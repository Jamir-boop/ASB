//! The messages between the machines of a group: `phone-members.test.mjs`.

use asb_engine::group::{MemberMessage, PeerDevice};

use super::messages::{device, message, numbered, ok};
use super::*;

const REMOTE: &str = "m:0123456789abcdef:one";

fn remote() -> Value {
    json!({
        "id": REMOTE, "machineId": "0123456789abcdef", "provider": "claude-desktop-code", "surface": "app", "remote": true,
        "canMessage": true, "hidden": { "memberPhoneMessage": true },
    })
}

async fn start() -> Engine {
    let local =
        json!({ "id": "one", "provider": "claude-desktop-code", "surface": "app", "reference": "asb:1/made-up/one" });
    let engine = setup("relay bind group", json!([local, remote()])).start().await;
    engine.fakes.turn("message", true);
    engine
}

impl Engine {
    /// A message that another machine sends to a row here.
    async fn member_say(&self, row: &str, body: &Value, device_id: &str) -> (u16, Value) {
        let field = |name: &str| body.get(name).map(|value| Lossless::from(value.clone()));
        let message = MemberMessage {
            thread_id: row.to_owned(),
            message_id: field("messageId"),
            text: field("text"),
            files: field("files"),
            device: PeerDevice { id: device_id.to_owned(), name: "Pixel".into() },
            file_device_id: None,
            is_from_board: false,
        };
        let reply = self.server.message_member(message).await.unwrap();
        (reply.status, reply.body.to_value())
    }
}

fn error(text: &str) -> Value {
    json!({ "error": text })
}

/// `phone-members.test.mjs` 558
#[test]
fn the_member_message_route_takes_a_local_row_only() {
    run(async {
        let engine = start().await;
        let reply = engine.member_say(REMOTE, &message("a", "Hello."), "phone-1").await;
        assert_eq!(reply, (409, error("This session cannot get messages from the phone.")));
        assert_eq!(engine.calls(), NONE);
    });
}

/// `phone-members.test.mjs` 571
#[test]
fn the_member_composer_runs_the_checks_with_its_own_switch_inbox_relay_and_once_list() {
    run(async {
        let engine = start().await;
        let sent = || (200, json!({ "sent": true }));
        let say = async |body: Value, device_id: &str| engine.member_say("one", &body, device_id).await;
        for body in [
            json!({}),
            message("A", "x"),
            json!({ "messageId": "a".repeat(32) }),
            message("a", ""),
            message("a", "bell\u{7}"),
            json!({ "messageId": "a".repeat(32), "text": 1 }),
        ] {
            assert_eq!(say(body.clone(), "phone-1").await, (400, error("Invalid message.")), "{body}");
        }
        let long = message("a", &format!("  {}  ", "\u{1fa81}".repeat(32_001)));
        assert_eq!(say(long, "phone-1").await, (413, error("The message is too long.")));
        assert_eq!(engine.calls(), NONE);
        assert_eq!(say(message("a", "Hello."), "phone-1").await, sent());
        let frame = engine.frames().remove(0);
        assert_eq!(frame.sender["sessionId"], "81bbf069-afff-4815-8763-e0eed49d4d0b");
        assert_eq!((str(&frame.message["text"]), &frame.sender["name"]), ("Hello.", &json!("user")));
        assert_eq!(say(message("a", "Hello."), "phone-1").await, sent());
        assert_eq!(engine.frames().len(), 0);
        engine.fakes.hold("deliver");
        let (first, second) = tokio::join!(say(message("d", "x"), "phone-1"), async {
            until("write", || engine.count_of("deliver") == 1).await;
            let second = say(message("d", "x"), "phone-1").await;
            engine.fakes.release("deliver");
            second
        });
        assert_eq!((first, second), (sent(), (409, error("This message is being sent."))));
        for number in 0..118 {
            assert_eq!(say(numbered(number), "phone-1").await, sent());
        }
        let too_many = (429, error("Too many messages. Try again in a minute."));
        assert_eq!(say(message("f", "x"), "phone-1").await, too_many);
        assert_eq!(say(message("e", "x"), "phone-2").await, sent());
        engine.fakes.turn("message", false);
        assert_eq!(say(message("1", "x"), "phone-3").await, (404, error("Route is not available.")));
        engine.fakes.turn("message", true);
        engine.reply_to("bind", json!({ "ok": false, "code": "not-live" }));
        let offline = (409, error("Open the session on the PC to send a message."));
        assert_eq!(say(message("2", "x"), "phone-3").await, offline);
        engine.fakes.replies.borrow_mut().clear();
        engine.fakes.turn("running", false);
        let no_relay = (409, error("Cannot send now: the ASB message relay is not running on the PC."));
        assert_eq!(say(message("2", "x"), "phone-4").await, no_relay);
    });
}

/// `phone-members.test.mjs` 615
#[test]
fn the_home_maps_a_member_message_reply() {
    run(async {
        let engine = start().await;
        let phone = |number: usize| device(&format!("map-{number}"), "Pixel");
        ok(&engine.say_as(REMOTE, &message("a", "Hello."), &phone(0)).await);
        let body = js::stringify(&message("a", "Hello."));
        let from = "{\"id\":\"map-0\",\"name\":\"Pixel\"}";
        assert_eq!(engine.calls(), [json!(["sendPhoneMessage", REMOTE, body, from, [], false])]);
        let not_confirmed = "Not confirmed. Try again: the session gets it only once.";
        let cannot = "Cannot send now. Try again on the PC.";
        let known = [
            (400, "Invalid message."),
            (404, "Route is not available."),
            (409, "Open the session on the PC to send a message."),
            (409, "This session cannot take typing from the phone. Send it on the PC."),
            (
                409,
                "This session cannot take typing from the phone. Send it on the PC. Run the session in kitty or tmux to send from the phone.",
            ),
            (409, "This session cannot get messages from the phone."),
            (409, "Cannot send now: the ASB message relay is not running on the PC."),
            (409, cannot),
            (413, "The message is too long."),
            (429, "Too many messages. Try again in a minute."),
            (400, "A file is missing. Attach it again."),
            (413, "The file is too large."),
            (507, "The phone files folder is full."),
        ];
        let known = known.map(|(status, text)| (status, error(text), (status, text)));
        let others = [
            (200, json!({ "sent": "yes" }), (503, not_confirmed)),
            (200, json!({ "sent": true, "extra": 1 }), (503, not_confirmed)),
            (409, error("This message is being sent."), (503, not_confirmed)),
            (409, error("Some new text."), (409, cannot)),
            (418, error("Teapot."), (409, cannot)),
            (502, error("x"), (503, not_confirmed)),
        ];
        for (number, (status, body, wanted)) in known.into_iter().chain(others).enumerate() {
            engine.reply_to("sendPhoneMessage", json!({ "status": status, "body": body }));
            let answer = engine.say_as(REMOTE, &numbered(number), &phone(number + 1)).await;
            assert_eq!(answer.error(), (wanted.0, wanted.1.to_owned()), "{status} {body}");
        }
        engine.fakes.replies.borrow_mut().clear();
        engine.fakes.calls.take();
        engine.fakes.hold("sendPhoneMessage");
        let (body, from) = (message("d", "Hello."), phone(99));
        let (first, second) = tokio::join!(engine.say_as(REMOTE, &body, &from), async {
            until("forward", || engine.count_of("sendPhoneMessage") == 1).await;
            let second = engine.say_as(REMOTE, &body, &from).await;
            engine.fakes.release("sendPhoneMessage");
            second
        });
        ok(&first);
        assert_eq!(second.error(), (409, "This message is being sent.".to_owned()));
        assert_eq!(engine.count_of("sendPhoneMessage"), 1);
    });
}
