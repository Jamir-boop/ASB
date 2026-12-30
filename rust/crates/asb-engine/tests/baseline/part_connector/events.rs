//! The inbox events: the callback host is a function that records each POST.

use std::collections::VecDeque;

use asb_core::connector::inbox_tail;
use asb_engine::connector::{Post, events_path, forget_events, sign_webhook};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use sha2::{Digest as _, Sha256};

use super::*;

const CALLBACK: &str = "https://connectors.api.openai.com/webhook/mcp-events/cb-path-1";
const DAY_MS: f64 = 86_400_000.0;
/// 2026-12-18T10:00:00Z
const START: f64 = 1_797_588_000_000.0;
const SUBSCRIBE: &str = "events/subscribe";
const HOUR_MS: f64 = 3_600_000.0;

fn whsec(length: usize, byte: u8) -> String {
    format!("whsec_{}", BASE64_STANDARD.encode(vec![byte; length]))
}

#[derive(Clone)]
struct Sent {
    url: String,
    headers: Vec<(&'static str, String)>,
    raw: String,
    body: Value,
}

impl Sent {
    fn header(&self, name: &str) -> &str {
        &self.headers.iter().find(|(key, _)| *key == name).unwrap().1
    }

    fn assert_signed(&self, secret: &str) {
        let [id, timestamp] = ["webhook-id", "webhook-timestamp"].map(|name| self.header(name));
        assert_eq!(self.header("webhook-signature"), sign_webhook(secret, id, timestamp, &self.raw));
    }
}

type PostReply = Result<(u16, String), &'static str>;

/// The connector with a made-up callback host.
struct EventsWorld {
    world: World,
    file: PathBuf,
    posts: Rc<RefCell<Vec<Sent>>>,
    /// The next replies of the callback. Without one, it gives a challenge back, else 200.
    replies: Rc<RefCell<VecDeque<PostReply>>>,
    /// The next POST waits for this.
    held: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
    logs: Lines,
    secret: String,
}

impl EventsWorld {
    fn new() -> Self {
        let mut world =
            World::new(config(json!({ "work": entry("c", json!({ "app": "chatgpt", "title": "GPT work" })),
            "default": entry("a", json!({})) })));
        world.counts_usage = false;
        world.now.set(START);
        let file = world.folder.path().join("state/connector-events.json");
        Self {
            world,
            file,
            posts: Rc::default(),
            replies: Rc::default(),
            held: Rc::default(),
            logs: Lines::default(),
            secret: whsec(32, 7),
        }
    }

    async fn start(&self) -> Service {
        let (posts, replies, held, log) =
            (self.posts.clone(), self.replies.clone(), self.held.clone(), self.logs.clone());
        let post: Post = Rc::new(move |url, headers, raw| {
            let body = js::parse(&raw).unwrap();
            let echo = match body["challenge"].as_str() {
                Some(challenge) => js::stringify(&json!({ "challenge": challenge })),
                None => String::new(),
            };
            posts.borrow_mut().push(Sent { url, headers, raw, body });
            let reply = replies.borrow_mut().pop_front().unwrap_or(Ok((200, echo)));
            let held = held.take();
            Box::pin(async {
                if let Some(held) = held {
                    let _ = held.await;
                }
                reply
            })
        });
        let options = EventsOptions {
            file: self.file.clone(),
            post,
            hosts: vec!["connectors.api.openai.com".into()],
            log: Rc::new(move |line| log.push(line)),
        };
        self.world.serve(Some(options)).await
    }

    fn params(&self, extra: Value) -> Value {
        let mut params = json!({ "name": "inbox.message", "arguments": {}, "cursor": null,
            "delivery": { "mode": "webhook", "url": CALLBACK, "secret": self.secret } });
        for (key, value) in extra.as_object().unwrap() {
            if key == "delivery" {
                params[key].as_object_mut().unwrap().extend(value.as_object().unwrap().clone());
            } else {
                params[key] = value.clone();
            }
        }
        params
    }

    /// Subscribes the account of this letter to a callback, and gives the ID.
    async fn subscribe(&self, service: &Service, letter: &str, url: &str) -> String {
        let reply = service.rpc(letter, SUBSCRIBE, self.params(json!({ "delivery": { "url": url } }))).await;
        assert!(reply["result"].is_object(), "{reply}");
        str(&reply["result"]["id"]).into()
    }

    fn events(&self) -> Vec<Sent> {
        self.posts.borrow().iter().filter(|sent| sent.body["type"] != "verification").cloned().collect()
    }

    fn store(&self) -> Value {
        read_json(&self.file)
    }

    fn subscriptions(&self) -> usize {
        self.store()["subscriptions"].as_object().unwrap().len()
    }

    fn step(&self, ms: f64) {
        self.world.now.set(self.world.now.get() + ms);
    }

    /// Leaves a message after the 60 s of the last round, and says so.
    fn message(&self, service: &Service, label: &str, from: &str) {
        self.step(61_000.0);
        self.world.queue(label, from, "x");
        poke(service, label);
    }

    fn has_log(&self, line: &str) -> bool {
        self.logs.all().iter().any(|known| known == line)
    }
}

fn poke(service: &Service, label: &str) {
    service.connector.events.as_ref().unwrap().poke(label);
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn iso(ms: f64) -> String {
    js::to_iso_string(ms).unwrap()
}

#[test]
fn sign_webhook_gives_the_v1_hmac_sha256_of_id_timestamp_body_with_the_decoded_key() {
    // From Node.js 24: createHmac('sha256', Buffer.alloc(32, 7)).
    let body = r#"{"eventId":"evt_1","name":"inbox.message"}"#;
    assert_eq!(
        sign_webhook(&whsec(32, 7), "evt_1", "1766052000", body),
        "v1,Gbuq/S9wM1qZdU8qJq6WWODGnN0jhBli3k29uuavBrg="
    );
}

#[test]
fn subscribe_verifies_the_callback_with_a_signed_challenge_then_saves_one_subscription_for_7_days() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        let reply = service.rpc("c", SUBSCRIBE, world.params(json!({}))).await;
        let text = js::stringify(&reply);
        assert!(!text.contains("whsec_") && !text.contains("cb-path"), "{text}");
        let id = str(&reply["result"]["id"]).to_owned();
        assert!(id.len() == 36 && id.starts_with("sub_"), "{id}");
        let expected =
            json!({ "id": id, "refreshBefore": iso(START + 7.0 * DAY_MS), "cursor": null, "truncated": false });
        assert_eq!(reply["result"], expected);
        let check = world.posts.borrow()[0].clone();
        assert_eq!((&*check.url, &check.body["type"]), (CALLBACK, &json!("verification")));
        assert!(check.header("webhook-id").starts_with("msg_verification_"));
        assert_eq!(check.header("webhook-timestamp"), "1797588000");
        check.assert_signed(&world.secret);
        assert_eq!(check.header("content-type"), "application/json");
        assert_eq!(check.header("X-MCP-Subscription-Id"), id);

        // The same params again: the same id, one entry, a new secret and a new time.
        world.step(1000.0);
        let secret = whsec(24, 9);
        let params = world.params(json!({ "delivery": { "secret": secret }, "ttlMs": 3_600_000 }));
        let again = service.rpc("c", SUBSCRIBE, params).await;
        assert_eq!(again["result"]["id"], *id);
        assert_eq!(again["result"]["refreshBefore"], iso(START + 1000.0 + HOUR_MS));
        let owner: String = Sha256::digest("C".repeat(43)).iter().map(|byte| format!("{byte:02x}")).collect();
        let subscription = json!({ "label": "work", "owner": owner, "name": "inbox.message", "url": CALLBACK, "secret": secret,
            "refreshBeforeMs": START + 1000.0 + HOUR_MS });
        let saved = world.store();
        assert_eq!(js::parse(&js::stringify(&subscription)).unwrap(), saved["subscriptions"][&id]);
        assert_eq!((world.subscriptions(), &saved["notified"]), (1, &json!({ "work": 0 })));
        // A ttlMs over 7 days gets 7 days; a ttlMs that is not a positive number gets 7 days too.
        for ttl in [json!(30.0 * DAY_MS), Value::Null, json!(-5), json!("x")] {
            let reply = service.rpc("c", SUBSCRIBE, world.params(json!({ "ttlMs": ttl }))).await;
            assert_eq!(reply["result"]["refreshBefore"], iso(START + 1000.0 + 7.0 * DAY_MS));
        }
        #[cfg(unix)]
        assert_eq!((mode(&world.file), mode(world.file.parent().unwrap())), (0o600, 0o700));
        assert_eq!(world.logs.all(), vec![format!("events work subscribe ok {id}"); 6]);
    });
}

#[test]
fn subscribe_refuses_a_failed_challenge_a_timeout_and_bad_params_with_the_right_json_rpc_errors() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        for (reply, reason) in [
            (Ok((200, r#"{"challenge":"wrong"}"#.to_owned())), "challenge_failed"),
            (Ok((500, String::new())), "challenge_failed"),
            (Err("timeout"), "timeout"),
            (Err("network error"), "challenge_failed"),
        ] {
            world.replies.borrow_mut().push_back(reply);
            let error = service.rpc("c", SUBSCRIBE, world.params(json!({}))).await["error"].clone();
            assert_eq!(
                error,
                json!({ "code": -32015, "message": "CallbackEndpointError", "data": { "reason": reason } })
            );
        }
        assert!(!world.file.exists());

        let posts = world.posts.borrow().len();
        let refused = async |extra: Value, message: &str| {
            let error = service.rpc("c", SUBSCRIBE, world.params(extra)).await["error"].clone();
            assert_eq!(error, json!({ "code": -32602, "message": message }));
        };
        let long = format!("https://connectors.api.openai.com/{}", "a".repeat(2048));
        for url in [
            json!("https://evil.example/x"),
            json!("http://connectors.api.openai.com/x"),
            json!("https://connectors.api.openai.com:8443/x"),
            json!("https://user@connectors.api.openai.com/x"),
            json!("https://u:p@connectors.api.openai.com/x"),
            json!(long),
            json!("not a url"),
            json!(7),
        ] {
            refused(json!({ "delivery": { "url": url } }), "The callback URL is not allowed.").await;
        }
        for secret in [
            json!("whsec_short"),
            json!(whsec(23, 0)),
            json!(whsec(65, 0)),
            json!(BASE64_STANDARD.encode([0; 32])),
            json!("whsec_!!!!"),
            Value::Null,
        ] {
            refused(json!({ "delivery": { "secret": secret } }), "The delivery secret is not valid.").await;
        }
        refused(json!({ "name": "inbox.other" }), "Unknown event.").await;
        refused(json!({ "arguments": { "label": "x" } }), "inbox.message takes no arguments.").await;
        refused(json!({ "delivery": { "mode": "poll" } }), "Only webhook delivery is supported.").await;
        assert_eq!(world.posts.borrow().len(), posts);

        // The four failed tries above used 4 of the 10 subscribe calls of this hour; a new hour starts.
        world.step(HOUR_MS);
        // Five subscriptions for one account; a sixth new one is refused, a refresh of one of the five is fine.
        let url = |index: u8| format!("{CALLBACK}-{index}");
        for index in 0..5 {
            world.subscribe(&service, "c", &url(index)).await;
        }
        refused(json!({ "delivery": { "url": url(5) } }), "Too many subscriptions for this account.").await;
        world.subscribe(&service, "c", &url(2)).await;
        world.subscribe(&service, "a", &url(5)).await;
        assert_eq!(world.subscriptions(), 6);
        // A subscription whose time is over does not count.
        world.step(7.0 * DAY_MS + 1.0);
        world.subscribe(&service, "c", &url(6)).await;
        assert_eq!(world.subscriptions(), 1);
    });
}

#[test]
fn a_new_inbox_message_sends_one_signed_event_to_each_subscription_coalesced_to_one_round_in_60_s() {
    limited(async {
        let world = EventsWorld::new();
        // The tools stamp a message with the real clock, so the made-up clock must not be a week from it.
        world.world.now.set(js::now_ms() as f64);
        // A message that waits before the subscription does not fire.
        world.world.queue("work", "Old session", "old");
        let service = world.start().await;
        let second_url = format!("{CALLBACK}-2");
        let first = world.subscribe(&service, "c", CALLBACK).await;
        let second = world.subscribe(&service, "c", &second_url).await;
        assert_eq!(world.store()["notified"], json!({ "work": 1 }));
        poke(&service, "work");
        quiet().await;
        assert!(world.events().is_empty());

        // message_account queues and pokes.
        world.step(1000.0);
        let text = "Please look at the plan.";
        let sent = service.tool("a", "message_account", json!({ "account": "work", "text": text })).await;
        assert!(!sent.0, "{}", sent.1);
        until(|| world.events().len() == 2).await;
        let now = world.world.now.get();
        for (url, id) in [(CALLBACK, &first), (&*second_url, &second)] {
            let sent = world.events().into_iter().find(|sent| sent.url == url).unwrap();
            let event_id = str(&sent.body["eventId"]);
            assert!(event_id.len() == 36 && event_id.starts_with("evt_"), "{event_id}");
            let data = json!({ "from": "default (Claude Duet account)", "waiting": 2 });
            let body = json!({ "eventId": event_id, "name": "inbox.message", "timestamp": iso(now), "data": data, "cursor": null });
            assert_eq!(sent.raw, js::stringify(&body));
            assert_eq!(sent.header("webhook-id"), event_id);
            assert_eq!(sent.header("webhook-timestamp"), format!("{}", (now / 1000.0).floor()));
            sent.assert_signed(&world.secret);
            assert_eq!(sent.header("X-MCP-Subscription-Id"), id);
            assert_eq!(sent.header("content-type"), "application/json");
        }
        until(|| world.store()["notified"]["work"] == 2).await;

        // Two messages inside the 60 s go in one later event.
        world.step(2000.0);
        for from in ["Session A", "Session B"] {
            world.world.queue("work", from, "a");
            poke(&service, "work");
        }
        quiet().await;
        assert_eq!(world.events().len(), 2);
        assert_eq!(world.world.timers.count(58_000.0), 1);
        world.step(58_000.0);
        world.world.timers.fire(58_000.0).await;
        until(|| world.events().len() == 4).await;
        let data = json!({ "from": "Session B", "waiting": 4 });
        assert!(world.events()[2..].iter().all(|sent| sent.body["data"] == data));
        until(|| world.store()["notified"]["work"] == 4).await;

        // A new connector on the same store (a restart) sends nothing again.
        world.step(120_000.0);
        let restarted = world.start().await;
        restarted.connector.events.as_ref().unwrap().start().unwrap();
        quiet().await;
        assert_eq!(world.events().len(), 4);

        // A message from another process (asb connector send): the folder watch sees it.
        world.world.queue("work", "CLI", "from the CLI");
        #[cfg(target_os = "linux")]
        {
            // Linux gives a user few watchers (128 as a rule), and the programs of the PC can hold all of them. Then the scan each 60 s sees it.
            use asb_engine::watchers::{FileWatch as _, SystemWatch};
            let folder = world.world.inbox();
            if SystemWatch::default().watch(folder.to_str().unwrap(), false, Rc::new(|_| {})).is_err() {
                world.world.timers.fire(60_000.0).await;
            }
        }
        until(|| world.events().len() == 6).await;
        assert_eq!(world.events()[4].body["data"], json!({ "from": "CLI", "waiting": 5 }));
        // The scan each 60 s is the fallback.
        assert!(world.world.timers.count(60_000.0) > 0);
        restarted.close().await;
        assert_eq!(world.world.timers.count(60_000.0), 0);

        // No log line holds a secret or the callback path.
        let logs = world.logs.all().join("\n");
        for part in ["whsec_", "cb-path", "webhook/", "CCCCCCCCCC", "AAAAAAAAAA"] {
            assert!(!logs.contains(part), "{part}");
        }
        assert!(world.has_log(&format!("events work delivered {first} HTTP 200")));
    });
}

#[test]
fn delivery_drops_on_410_stops_on_413_and_retries_other_failures_with_the_same_event_id() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        let id = world.subscribe(&service, "c", CALLBACK).await;
        let failed = |status| Ok((status, String::new()));
        let timers = &world.world.timers;

        // 500, then a timeout, then 200: three tries of one event.
        world.replies.borrow_mut().extend([failed(500), Err("timeout")]);
        world.message(&service, "work", "One");
        for (tries, wait) in [(1, 5_000.0), (2, 30_000.0)] {
            until(|| world.events().len() == tries && timers.count(wait) == 1).await;
            world.step(wait);
            timers.fire(wait).await;
        }
        until(|| world.has_log(&format!("events work delivered {id} HTTP 200"))).await;
        let tries = world.events();
        assert_eq!(tries.len(), 3);
        assert!(tries.iter().all(|sent| sent.raw == tries[0].raw));
        let mut signatures: Vec<_> = tries.iter().map(|sent| sent.header("webhook-signature")).collect();
        signatures.dedup();
        assert_eq!(signatures.len(), 3);
        tries.iter().for_each(|sent| sent.assert_signed(&world.secret));

        // Three failures: give up, and the next message is a new event.
        world.replies.borrow_mut().extend([failed(502), failed(502), failed(502)]);
        world.message(&service, "work", "Two");
        timers.fire(5_000.0).await;
        timers.fire(30_000.0).await;
        until(|| world.has_log(&format!("events work delivery failed {id} HTTP 502"))).await;
        assert_eq!(world.events().len(), 6);
        assert_ne!(world.events()[3].body["eventId"], tries[0].body["eventId"]);

        // 413: no retry.
        world.replies.borrow_mut().push_back(failed(413));
        world.message(&service, "work", "Three");
        until(|| world.has_log(&format!("events work delivery failed {id} HTTP 413"))).await;
        quiet().await;
        assert_eq!((world.events().len(), timers.count(5_000.0), world.subscriptions()), (7, 0, 1));

        // 410: the subscription goes, and no more events go to it.
        world.replies.borrow_mut().push_back(failed(410));
        world.message(&service, "work", "Four");
        until(|| world.subscriptions() == 0).await;
        world.message(&service, "work", "Five");
        quiet().await;
        assert_eq!(world.events().len(), 8);
        assert!(world.has_log(&format!("events work delivery failed {id} HTTP 410, subscription removed")));
    });
}

#[test]
fn a_rotate_a_removed_device_an_unsubscribe_and_forget_connector_events_end_subscriptions() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        world.subscribe(&service, "c", CALLBACK).await;
        let id = world.subscribe(&service, "a", CALLBACK).await;

        // A device that the owner removed (HTTP 401) loses its subscriptions; no answer skips the round and keeps the mark.
        world.world.answer(|_| Ok((503, None)));
        world.message(&service, "default", "S");
        quiet().await;
        assert_eq!(world.store()["notified"]["default"], 0);
        world.world.answer(|_| Ok((401, None)));
        world.message(&service, "default", "S");
        until(|| world.subscriptions() == 1).await;
        assert!(world.has_log(&format!("events default delivery failed {id} device removed, subscription removed")));
        world.world.answer(|_| ok(json!({})));

        // A rotate (a new URL secret) ends the subscription.
        world.world.config.borrow_mut()["connectors"]["work"]["secret"] = secret("r").into();
        world.message(&service, "work", "S");
        until(|| world.subscriptions() == 0).await;
        quiet().await;
        assert!(world.events().is_empty());

        // unsubscribe removes; a second unsubscribe answers {} too.
        let id = world.subscribe(&service, "r", CALLBACK).await;
        assert_eq!(world.subscriptions(), 1);
        let params =
            json!({ "name": "inbox.message", "arguments": {}, "delivery": { "mode": "webhook", "url": CALLBACK } });
        for _ in 0..2 {
            let reply = service.rpc("r", "events/unsubscribe", params.clone()).await;
            assert_eq!((&reply["result"], world.subscriptions()), (&json!({}), 0));
        }
        let gone = format!("events work unsubscribe {id}");
        assert_eq!(world.logs.all().iter().filter(|line| **line == gone).count(), 1);

        // unpair uses `forget`: the label's subscriptions and mark go.
        world.subscribe(&service, "r", CALLBACK).await;
        world.subscribe(&service, "a", CALLBACK).await;
        forget_events(&world.file, &["work".into()]).unwrap();
        let left = world.store();
        let labels: Vec<_> = left["subscriptions"].as_object().unwrap().values().map(|value| &value["label"]).collect();
        assert_eq!(labels, ["default"]);
        assert_eq!(left["notified"].as_object().unwrap().keys().collect::<Vec<_>>(), ["default"]);
        #[cfg(unix)]
        assert_eq!(mode(&world.file), 0o600);
        let logs = world.logs.all().join("\n");
        assert!(!logs.contains("whsec_") && !logs.contains("cb-path"));
    });
}

#[test]
fn subscribe_calls_are_limited_to_10_an_hour_for_each_label_refused_before_the_verification_post() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        for _ in 0..10 {
            world.subscribe(&service, "c", CALLBACK).await;
        }
        let refused = service.rpc("c", SUBSCRIBE, world.params(json!({}))).await["error"].clone();
        let message = "Too many subscribe calls for this account. Try again later.";
        assert_eq!(refused, json!({ "code": -32602, "message": message }));
        assert_eq!(world.posts.borrow().len(), 10);
        // Another label has its own limit, and the hour ends.
        world.subscribe(&service, "a", CALLBACK).await;
        world.step(HOUR_MS);
        world.subscribe(&service, "c", CALLBACK).await;
    });
}

#[test]
fn a_stored_callback_that_is_no_longer_allowed_gets_no_post_and_is_deleted() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        let id = world.subscribe(&service, "c", CALLBACK).await;
        let mut changed = world.store();
        changed["subscriptions"][&id]["url"] = "https://evil.example/x".into();
        std::fs::write(&world.file, js::stringify(&changed)).unwrap();
        world.message(&service, "work", "Session");
        until(|| world.subscriptions() == 0).await;
        quiet().await;
        assert_eq!(world.posts.borrow().len(), 1);
    });
}

#[test]
fn connector_events_path_is_in_the_asb_state_folder() {
    let env = env(&[("XDG_STATE_HOME", "/tmp/state")]);
    assert_eq!(events_path(&env, Platform::Linux, "/home/x"), "/tmp/state/asb/connector-events.json");
}

const READ_OF_A_FOLDER_FAILED: &str =
    if cfg!(windows) { "events work delivery failed - OS error 1" } else { "events work delivery failed - EISDIR" };

/// Finding 41 and the first worker's rule: an events file that cannot be read stays, and the request gets an empty HTTP 500.
#[test]
fn an_unreadable_events_file_is_not_replaced() {
    limited(async {
        let world = EventsWorld::new();
        std::fs::create_dir_all(world.file.join("kept")).unwrap();
        let service = world.start().await;
        for method in [SUBSCRIBE, "events/unsubscribe"] {
            let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": world.params(json!({})) });
            let reply = service.post("c", &[], &js::stringify(&body)).await;
            assert_eq!(reply.status, 500);
            assert!(reply.text.ends_with("\r\n\r\n0\r\n\r\n") || reply.text.ends_with("\r\n\r\n"), "{}", reply.text);
        }
        assert!(world.file.join("kept").is_dir());

        // Finding 42: a round tells the code of its error, and the service goes on.
        world.message(&service, "work", "Session");
        until(|| world.has_log(READ_OF_A_FOLDER_FAILED)).await;
        assert!(world.posts.borrow().is_empty());
        std::fs::remove_dir_all(&world.file).unwrap();
        world.subscribe(&service, "c", CALLBACK).await;
    });
}

/// Finding 42: an inbox that cannot be read is an error of the round too. The error of a bad file has no code.
#[test]
fn a_round_with_a_bad_inbox_tells_the_error() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        world.subscribe(&service, "c", CALLBACK).await;
        std::fs::create_dir_all(world.world.inbox()).unwrap();
        std::fs::write(world.world.inbox().join("work.json"), "{").unwrap();
        poke(&service, "work");
        until(|| world.has_log("events work delivery failed - error")).await;
        std::fs::remove_file(world.world.inbox().join("work.json")).unwrap();
        std::fs::create_dir(world.world.inbox().join("work.json")).unwrap();
        poke(&service, "work");
        until(|| world.has_log(READ_OF_A_FOLDER_FAILED)).await;
        assert!(world.events().is_empty());
    });
}

/// Finding 44: `from` and `waiting` come from one reading of the inbox, before the question to the gateway.
#[test]
fn an_event_has_the_sender_and_the_count_of_one_moment() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        world.subscribe(&service, "c", CALLBACK).await;
        let (inbox, now) = (world.world.inbox(), world.world.now.clone());
        world.world.answer(move |_| {
            // Another process leaves a message while the gateway answers.
            let wait = LockWait::blocking(2_000.0);
            queue_inbox_message(&inbox, "work", Some(Field::Text("Late")), Field::Text("x"), now.get(), wait).unwrap();
            ok(json!({}))
        });
        world.message(&service, "work", "First");
        until(|| world.events().len() == 1).await;
        assert_eq!(world.events()[0].body["data"], json!({ "from": "First", "waiting": 1 }));
        until(|| world.store()["notified"]["work"] == 1).await;
        assert_eq!(inbox_tail(&world.world.inbox(), "work", world.world.now.get()).unwrap().1, 2);
    });
}

/// Finding 45: the tools and the events share the 10 s in which the gateway is not asked again.
#[test]
fn a_tool_call_and_an_event_ask_the_gateway_once_in_10_s() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        world.subscribe(&service, "c", CALLBACK).await;
        world.step(100_000.0);
        assert!(!service.tool("c", "inbox", json!({})).await.0);
        assert_eq!(world.world.asked.borrow().len(), 1);
        world.step(9_999.0);
        world.world.queue("work", "S", "x");
        poke(&service, "work");
        until(|| world.events().len() == 1).await;
        assert_eq!(world.world.asked.borrow().len(), 1);
        world.step(1.0);
        assert!(!service.tool("c", "inbox", json!({})).await.0);
        assert_eq!(world.world.asked.borrow().len(), 2);
    });
}

/// A 410 whose delete fails counts as a failed POST, because the delete is in the `try` of the POST.
#[cfg(unix)]
#[test]
fn a_410_whose_delete_fails_is_tried_again() {
    use std::os::unix::fs::PermissionsExt as _;
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        let id = world.subscribe(&service, "c", CALLBACK).await;
        world.replies.borrow_mut().extend([Ok((410, String::new())), Ok((410, String::new()))]);
        // The lock of the store is its folder: with no right to write there, no file replaces the store.
        let folder = world.file.parent().unwrap().to_owned();
        if rustix::process::geteuid().is_root() {
            return;
        }
        world.message(&service, "work", "One");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        until(|| world.world.timers.count(5_000.0) == 1).await;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(world.subscriptions(), 1);
        world.world.timers.fire(5_000.0).await;
        until(|| world.has_log(&format!("events work delivery failed {id} HTTP 410, subscription removed"))).await;
        assert_eq!(world.subscriptions(), 0);
    });
}

/// CON-455: an open POST keeps the process, and its result is still saved; a wait for the next try does not.
#[test]
fn a_stop_waits_for_an_open_post_and_not_for_a_retry() {
    limited(async {
        let world = EventsWorld::new();
        let service = world.start().await;
        let id = world.subscribe(&service, "c", CALLBACK).await;
        let (answer, answered) = oneshot::channel();
        world.held.replace(Some(answered));
        world.message(&service, "work", "One");
        until(|| world.events().len() == 1).await;
        {
            let close = service.close();
            tokio::pin!(close);
            assert!(tokio::time::timeout(Duration::from_millis(50), &mut close).await.is_err());
            answer.send(()).unwrap();
            close.await;
        }
        assert!(world.has_log(&format!("events work delivered {id} HTTP 200")));
        assert_eq!(world.store()["notified"]["work"], 1);

        let service = world.start().await;
        world.replies.borrow_mut().push_back(Ok((500, String::new())));
        world.message(&service, "work", "Two");
        until(|| world.world.timers.count(5_000.0) == 1).await;
        service.close().await;
        assert_eq!(world.store()["notified"]["work"], 1);
    });
}

#[test]
fn webhooks_require_an_allowed_https_host_and_a_secret_of_24_to_64_bytes() {
    use asb_engine::connector::{callback_allowed, valid_webhook_secret};
    let hosts = ["events.test".to_owned()];
    for (url, valid) in [
        ("https://events.test/send", true),
        ("https://EVENTS.test:443/", true),
        ("http://events.test/", false),
        ("https://events.test:123/", false),
        ("https://events.test.example/", false),
        ("https://user@events.test/", false),
        ("", false),
    ] {
        assert_eq!(callback_allowed(url, &hosts), valid, "{url}");
    }
    for (length, valid) in [(0, false), (23, false), (24, true), (64, true), (65, false)] {
        assert_eq!(valid_webhook_secret(&whsec(length, 7)), valid);
    }
    assert!(!valid_webhook_secret(&whsec(32, 7)[6..]));
}
